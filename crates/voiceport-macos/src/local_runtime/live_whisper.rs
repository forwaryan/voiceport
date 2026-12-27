//! Only the live Whisper Tiny path decodes before the recording is sealed.
use super::{
    FileError, Incoming, Resampler, Transcript, check_cancel, decode_segment, offline_transcript,
    quiet_split, receive_packets,
};
use crate::local_audio::OFFLINE_SEGMENT_SAMPLES;
use std::{
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};
use voiceport_core::CancellationToken;

struct Segment {
    start: usize,
    samples: Vec<f32>,
}

fn next_segment(pcm: &[f32], start: &mut usize) -> Segment {
    let offset = *start;
    *start += quiet_split(&pcm[offset..]);
    Segment {
        start: offset,
        samples: pcm[offset..*start].to_vec(),
    }
}

fn enqueue_ready(sender: &SyncSender<Segment>, pcm: &[f32], start: &mut usize) -> bool {
    while pcm.len() - *start >= OFFLINE_SEGMENT_SAMPLES {
        if sender.try_send(next_segment(pcm, start)).is_err() {
            return false;
        }
    }
    true
}

fn decode_segments<D>(
    incoming: Receiver<Segment>,
    cancel: &CancellationToken,
    open: impl FnOnce() -> Result<D, String>,
) -> Result<(usize, Transcript), String>
where
    D: FnMut(&[f32]) -> Result<String, String>,
{
    check_cancel(cancel)?;
    let mut decode = open()?;
    let mut end = 0;
    let mut transcript = Transcript::default();
    for segment in incoming {
        check_cancel(cancel)?;
        if segment.start != end || segment.samples.is_empty() {
            return Err("本地转写分段不连续。".into());
        }
        decode_segment(&mut transcript, &segment.samples, cancel, || {
            decode(&segment.samples)
        })?;
        end += segment.samples.len();
    }
    Ok((end, transcript))
}

pub(super) fn recognize<D>(
    incoming: &Incoming,
    cancel: &CancellationToken,
    open: impl Fn() -> Result<D, String> + Sync,
) -> Result<String, FileError>
where
    D: FnMut(&[f32]) -> Result<String, String>,
{
    let mut pcm = Vec::new();
    let mut resampler = Resampler::default();
    let trial = thread::scope(|scope| -> Result<_, String> {
        // The decoder owns the native recognizer. A slow decode must never
        // block the PCM consumer or cause the microphone queue to overflow.
        let (sender, receiver) = mpsc::sync_channel(1);
        let trial_cancel = cancel.child_token();
        let _guard = trial_cancel.clone().drop_guard();
        let worker_cancel = trial_cancel.clone();
        let open = &open;
        let worker = thread::Builder::new().spawn_scoped(scope, move || {
            decode_segments(receiver, &worker_cancel, open)
        });
        let mut start = 0;
        let mut active = worker.is_ok();
        receive_packets(incoming, cancel, |packet| {
            pcm.extend(resampler.push(packet)?);
            if active && !enqueue_ready(&sender, &pcm, &mut start) {
                trial_cancel.cancel();
                active = false;
            }
            Ok(())
        })?;
        // Only a normal, fault-free close can reach the resampler tail or retry.
        pcm.extend(resampler.finish()?);
        check_cancel(cancel)?;
        // The last resampled frame can itself complete a 30-second window.
        // Capture has ended, so waiting for a queue slot is safe here.
        while active && start < pcm.len() {
            active = sender.send(next_segment(&pcm, &mut start)).is_ok();
        }
        drop(sender);
        let result = worker.ok().and_then(|worker| worker.join().ok());
        Ok(result.filter(|_| active).and_then(Result::ok))
    })?;
    check_cancel(cancel)?;
    if !pcm.iter().any(|s| s.abs() > 0.0001) {
        return Err(FileError::NoSpeech);
    }
    let transcript = match trial {
        Some((end, transcript)) if end == pcm.len() => transcript,
        _ => {
            // Never reuse a failed recognizer or mix its prefix with the retry.
            let mut decode = open()?;
            offline_transcript(&pcm, cancel, |samples, _| decode(samples))?
        }
    };
    check_cancel(cancel)?;
    let text = transcript.current("");
    if text.is_empty() {
        return Err(FileError::NoText);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_audio::{self, Input, MAX_SAMPLES, Packet, RATE};
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    fn send(input: &Input, samples: &[f32]) {
        for chunk in samples.chunks(8000) {
            input
                .send(Packet {
                    rate: RATE as f64,
                    channels: 1,
                    samples: chunk.to_vec(),
                })
                .unwrap();
        }
    }

    #[test]
    fn live_decode_precedes_stop_and_covers_every_sample_once() {
        for length in [30 * RATE - 1, 30 * RATE, 30 * RATE + 1, MAX_SAMPLES] {
            let mut pcm = vec![0.25; length];
            for second in (27..180).step_by(27) {
                let start = second * RATE;
                if start + RATE / 10 <= length {
                    pcm[start..start + RATE / 10].fill(0.0);
                }
            }
            pcm[length - 1] = 0.75;
            let (input, incoming) = local_audio::channel();
            let (decoded, progress) = mpsc::channel();
            let calls = Mutex::new(Vec::new());
            let cancel = CancellationToken::new();
            let result = thread::scope(|scope| {
                let calls = &calls;
                let worker = scope.spawn(move || {
                    recognize(&incoming, &cancel, || {
                        Ok(|samples: &[f32]| {
                            let mut calls = calls.lock().unwrap();
                            calls.push(samples.to_vec());
                            decoded.send(samples.len()).unwrap();
                            Ok(calls.len().to_string())
                        })
                    })
                });
                let mut sent = 0;
                let mut consumed = 0;
                while consumed + OFFLINE_SEGMENT_SAMPLES < length {
                    let end = consumed + OFFLINE_SEGMENT_SAMPLES + 1;
                    send(&input, &pcm[sent..end]);
                    sent = end;
                    consumed += progress.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                send(&input, &pcm[sent..]);
                input.finish();
                worker.join().unwrap().unwrap()
            });
            let calls = calls.into_inner().unwrap();
            assert_eq!(calls.concat(), pcm);
            assert_eq!(
                result,
                (1..=calls.len())
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            if length >= OFFLINE_SEGMENT_SAMPLES {
                assert_eq!(calls[0].len(), 27 * RATE + RATE / 20);
            }
        }
    }

    #[test]
    fn full_queue_and_discontinuous_offsets_invalidate_the_trial() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut start = 0;
        let pcm = vec![0.5; 60 * RATE];
        assert!(!enqueue_ready(&tx, &pcm, &mut start));
        assert_eq!(rx.try_recv().unwrap().start, 0);
        tx.send(Segment {
            start,
            samples: vec![0.5],
        })
        .unwrap();
        drop(tx);
        assert!(
            decode_segments(rx, &CancellationToken::new(), || {
                Ok(|_: &[f32]| panic!("gap must be rejected"))
            })
            .is_err()
        );
    }

    #[test]
    fn retry_uses_fresh_decoder_and_full_pcm_only_after_clean_close() {
        for outcome in ["ok", "retry-fails", "cancel", "disconnect"] {
            let (input, incoming) = local_audio::channel();
            let pcm = vec![0.5; 31 * RATE];
            send(&input, &pcm);
            if outcome == "disconnect" {
                drop(input);
            } else {
                input.finish();
            }
            let cancel = CancellationToken::new();
            let opens = AtomicUsize::new(0);
            let replay = Mutex::new(Vec::new());
            let result = recognize(&incoming, &cancel, || {
                let attempt = opens.fetch_add(1, Ordering::SeqCst);
                let mut part = 0;
                let cancel = &cancel;
                let replay = &replay;
                Ok(move |samples: &[f32]| {
                    part += 1;
                    if attempt == 0 {
                        if outcome == "cancel" {
                            cancel.cancel();
                        }
                        return if part == 1 {
                            Ok("discard".into())
                        } else {
                            Err("tail".into())
                        };
                    }
                    replay.lock().unwrap().extend_from_slice(samples);
                    if outcome == "retry-fails" && part == 2 {
                        return Err("retry".into());
                    }
                    Ok("fresh".into())
                })
            });
            if matches!(outcome, "ok" | "retry-fails") {
                assert_eq!(opens.load(Ordering::SeqCst), 2);
                assert_eq!(replay.into_inner().unwrap(), pcm);
                if outcome == "ok" {
                    assert_eq!(result.unwrap(), "fresh fresh");
                } else {
                    assert!(
                        matches!(result, Err(FileError::Failed(message)) if message == "retry")
                    );
                }
            } else {
                assert!(result.is_err());
                assert_eq!(opens.load(Ordering::SeqCst), 1);
                assert!(replay.into_inner().unwrap().is_empty());
            }
        }
    }
}
