// Synthetic Sherpa library for app-local admission and native bridge tests.
#include "c-api.h"
#include <stdio.h>

extern "C" int vp_fixture_ort();

struct SherpaOnnxOnlineRecognizer {};
struct SherpaOnnxOnlineStream {};
struct SherpaOnnxOfflineRecognizer { bool subtitles; };
struct SherpaOnnxOfflineStream { bool subtitles; mutable int32_t frames = 0; };
using Online = SherpaOnnxOnlineRecognizer;
using Stream = SherpaOnnxOnlineStream;
using Offline = SherpaOnnxOfflineRecognizer;
using OfflineStream = SherpaOnnxOfflineStream;

const char *SherpaOnnxGetVersionStr() {
  return vp_fixture_ort() == 1 ? FIXTURE_ABI : nullptr;
}

static bool model_has_fixture_marker(const char *path) {
  FILE *encoder = fopen(path, "rb");
  if (!encoder) return false;
  int marker = fgetc(encoder);
  fclose(encoder);
  return marker == 1;
}

const Online *SherpaOnnxCreateOnlineRecognizer(const SherpaOnnxOnlineRecognizerConfig *config) {
  if (!model_has_fixture_marker(config->model_config.paraformer.encoder)) return nullptr;
  static const Online recognizer;
  return &recognizer;
}
const Stream *SherpaOnnxCreateOnlineStream(const Online *) {
  static const Stream stream;
  return &stream;
}
void SherpaOnnxDestroyOnlineRecognizer(const Online *) {}
void SherpaOnnxDestroyOnlineStream(const Stream *) {}
void SherpaOnnxOnlineStreamAcceptWaveform(const Stream *, int32_t, const float *, int32_t) {}
int32_t SherpaOnnxIsOnlineStreamReady(const Online *, const Stream *) { return 0; }
void SherpaOnnxDecodeOnlineStream(const Online *, const Stream *) {}
const char *SherpaOnnxGetOnlineStreamResultAsJson(const Online *, const Stream *) {
  return R"({"text":"synthetic"})";
}
void SherpaOnnxDestroyOnlineStreamResultJson(const char *) {}
void SherpaOnnxOnlineStreamInputFinished(const Stream *) {}
int32_t SherpaOnnxOnlineStreamIsEndpoint(const Online *, const Stream *) { return 0; }
void SherpaOnnxOnlineStreamReset(const Online *, const Stream *) {}
void SherpaOnnxOnlineStreamSetOption(const Stream *, const char *, const char *) {}

const Offline *SherpaOnnxCreateOfflineRecognizer(const SherpaOnnxOfflineRecognizerConfig *config) {
  if (!model_has_fixture_marker(config->model_config.whisper.encoder)) return nullptr;
  return new Offline{config->model_config.whisper.enable_segment_timestamps != 0};
}
void SherpaOnnxDestroyOfflineRecognizer(const Offline *recognizer) { delete recognizer; }
const OfflineStream *SherpaOnnxCreateOfflineStream(const Offline *recognizer) {
  return new OfflineStream{recognizer->subtitles};
}
void SherpaOnnxDestroyOfflineStream(const OfflineStream *stream) { delete stream; }
void SherpaOnnxAcceptWaveformOffline(const OfflineStream *stream, int32_t, const float *, int32_t frames) {
  stream->frames = frames;
}
#ifndef FIXTURE_OMIT_OFFLINE_DECODE
void SherpaOnnxDecodeOfflineStream(const Offline *, const OfflineStream *) {}
#endif
const SherpaOnnxOfflineRecognizerResult *SherpaOnnxGetOfflineStreamResult(const OfflineStream *stream) {
  auto *result = new SherpaOnnxOfflineRecognizerResult{};
  result->text = "synthetic offline";
  if (stream->subtitles) {
    static const float starts[] = {0.20f, 0.60f};
    static const float durations[] = {0.20f, 0.30f};
    static const char *const texts[] = {"synthetic", "offline"};
    result->segment_timestamps = starts;
    result->segment_durations = durations;
    result->segment_texts_arr = texts;
    // Reproduce engines that return valid timings but omit part of the text.
    result->segment_count = stream->frames >= 32000 ? 1 : 2;
    if (result->segment_count == 1) result->text = "synthetic";
  }
  return result;
}
void SherpaOnnxDestroyOfflineRecognizerResult(const SherpaOnnxOfflineRecognizerResult *result) { delete result; }
