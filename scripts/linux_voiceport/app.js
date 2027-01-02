"use strict";
const $ = id => document.getElementById(id);
const RECORDING_LIMIT_SECONDS = 179; // one second of encoder shutdown margin under server cap
const token = document.querySelector('meta[name="voiceport-token"]').content;
let recorder, stream, chunks = [], timer, started, busy = false, capturing = false, stopReason = null;
function status(value) { $("status").textContent = value; }
function controls() {
  $("record").disabled = busy || capturing;
  $("stop").disabled = !capturing;
  $("cancel").disabled = !capturing;
  $("result").readOnly = busy || capturing;
  $("file").disabled = busy || capturing;
  $("language").disabled = busy || capturing;
  $("model").disabled = busy || capturing;
  $("transcribe").disabled = busy || capturing || !$("file").files.length;
  $("copy").disabled = busy || capturing || !$("result").value;
  $("clear").disabled = busy || capturing || !$("result").value;
}
function clearResult() { $("result").value = ""; controls(); }
function stopTracks() { if (stream) stream.getTracks().forEach(t => t.stop()); stream = null; }
async function recognize(blob) {
  busy = true; capturing = false; clearResult();
  status("正在本地转写…"); controls();
  try {
    const res = await fetch("/transcribe/" + $("model").value + "/" + $("language").value, {
      method: "POST", headers: {"X-VoicePort-Token": token, "Content-Type": "application/octet-stream"}, body: blob
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "转写失败");
    $("result").value = data.text;
    status("完成 · " + data.duration_s + " 秒录音 · 用时 " + data.elapsed_s + " 秒 · " + data.model);
  } catch (err) { status("未转写成功：" + err.message); }
  finally { busy = false; controls(); }
}
function endRecording(cancel = false) {
  if (!capturing || !recorder || recorder.state !== "recording") return;
  // An already-ended audio source must not be reported as a complete take.
  if (cancel) stopReason = "cancel";
  else if (stream && stream.getAudioTracks().some(t => t.readyState === "live")) stopReason = "transcribe";
  else stopReason = null;
  capturing = false; busy = true;
  clearInterval(timer); controls();
  recorder.stop();
}
$("record").onclick = async () => {
  busy = true; controls();
  try {
    if (!navigator.mediaDevices || !window.MediaRecorder) throw new Error("当前浏览器不支持麦克风录音");
    stream = await navigator.mediaDevices.getUserMedia({audio: true});
    if (document.hidden) throw new Error("请回到听写页面后重新录音");
    recorder = new MediaRecorder(stream);
    chunks = []; stopReason = null;
    recorder.ondataavailable = e => { if (e.data.size) chunks.push(e.data); };
    recorder.onerror = () => {
      clearInterval(timer); recorder.onstop = null; stopTracks(); capturing = busy = false;
      chunks = []; status("录音失败，请重新开始"); controls();
    };
    recorder.onstop = () => {
      clearInterval(timer); stopTracks();
      if (stopReason !== "transcribe") {
        chunks = []; busy = capturing = false;
        $("timer").textContent = "00:00";
        status(stopReason === "cancel" ? "已取消录音，未转写" : "录音意外中断，请重新录音"); controls();
        return;
      }
      const blob = new Blob(chunks, {type: recorder.mimeType}); chunks = []; recognize(blob);
    };
    recorder.start(200); capturing = true; busy = false; started = performance.now();
    clearResult();
    $("timer").textContent = "00:00"; status("正在录音…"); controls();
    timer = setInterval(() => {
      const t = Math.floor((performance.now() - started) / 1000);
      const shown = Math.min(t, RECORDING_LIMIT_SECONDS);
      $("timer").textContent = String(Math.floor(shown / 60)).padStart(2, "0") + ":" + String(shown % 60).padStart(2, "0");
      if (t >= RECORDING_LIMIT_SECONDS) endRecording();
    }, 100);
  } catch (err) { stopTracks(); busy = capturing = false; status("无法开始录音：" + err.message); controls(); }
};
$("stop").onclick = () => endRecording();
$("cancel").onclick = () => endRecording(true);
$("result").oninput = controls;
$("file").onchange = controls;
$("transcribe").onclick = () => { const file = $("file").files[0]; if (file) recognize(file); };
$("copy").onclick = async () => {
  try { await navigator.clipboard.writeText($("result").value); status("已复制全文"); }
  catch (_) { $("result").focus(); $("result").select(); status("无法访问剪贴板，请手动复制选中文字"); }
};
$("clear").onclick = () => { clearResult(); status("已清空"); };
document.addEventListener("visibilitychange", () => {
  if (document.hidden && capturing) endRecording();
});
window.addEventListener("pagehide", stopTracks);
controls();
