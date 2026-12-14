#include "c-api.h"
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <exception>

#define FUNCTIONS(X) \
 X(SherpaOnnxGetVersionStr) \
 X(SherpaOnnxCreateOnlineRecognizer) X(SherpaOnnxDestroyOnlineRecognizer) \
 X(SherpaOnnxCreateOnlineStream) X(SherpaOnnxDestroyOnlineStream) \
 X(SherpaOnnxOnlineStreamAcceptWaveform) X(SherpaOnnxIsOnlineStreamReady) \
 X(SherpaOnnxDecodeOnlineStream) X(SherpaOnnxGetOnlineStreamResultAsJson) \
 X(SherpaOnnxDestroyOnlineStreamResultJson) X(SherpaOnnxOnlineStreamInputFinished) \
 X(SherpaOnnxOnlineStreamIsEndpoint) X(SherpaOnnxOnlineStreamReset) \
 X(SherpaOnnxOnlineStreamSetOption) \
 X(SherpaOnnxCreateOfflineRecognizer) X(SherpaOnnxDestroyOfflineRecognizer) \
 X(SherpaOnnxCreateOfflineStream) X(SherpaOnnxDestroyOfflineStream) \
 X(SherpaOnnxAcceptWaveformOffline) X(SherpaOnnxDecodeOfflineStream) \
 X(SherpaOnnxGetOfflineStreamResult) X(SherpaOnnxDestroyOfflineRecognizerResult)

#define CATCH_ERROR(target, capacity) \
  catch (const std::exception &e) { snprintf(target, capacity, "%s", e.what()); } \
  catch (...) { snprintf(target, capacity, "Unknown native inference exception"); }

#include <memory>
#include "transcribe/engine.h"

struct Runtime {
  std::unique_ptr<GgufRecognizer> gguf;
  void *ort = nullptr, *library = nullptr;
  const SherpaOnnxOnlineRecognizer *online = nullptr;
  const SherpaOnnxOnlineStream *stream = nullptr;
  const SherpaOnnxOfflineRecognizer *offline = nullptr;
  char error[1024] = {};
#define FIELD(name) decltype(&::name) name = nullptr;
  FUNCTIONS(FIELD)
#undef FIELD

  ~Runtime() {
    if (stream) SherpaOnnxDestroyOnlineStream(stream);
    if (online) SherpaOnnxDestroyOnlineRecognizer(online);
    if (offline) SherpaOnnxDestroyOfflineRecognizer(offline);
    if (library) dlclose(library);
    if (ort) dlclose(ort);
  }
};
// Keep these values aligned with ModelKind::native_mode in local_models.rs.
enum ModelMode {
  Paraformer = 1, WhisperTiny = 2, WhisperTurbo = 3, SenseVoice = 4,
  ParakeetTdtV3 = 5, ParakeetTdtV2 = 6, ParakeetUnified = 7, Nemotron = 8
};

// The pinned 2.0.1 C ABI (af2d8d81dbfa61c4cea4c568da78f3982edca005)
// preserves the online/model layouts in our vendored 1.12.37 header. The
// offline recognizer config adds only this zero-default CTC/FST tail. Supply
// its full storage to 2.0.1; 1.12.37 reads the original prefix. Keeping both
// version checks permits existing installations to keep their working engine.
struct OfflineConfigStorage {
  SherpaOnnxOfflineRecognizerConfig config = {};
  const char *ctc_fst_graph = nullptr;
  int32_t ctc_fst_max_active = 0;
};

static bool check_runtime_configuration(const char *version, int mode,
    char *error, size_t capacity) {
  if (mode < Paraformer || mode > Nemotron) {
    snprintf(error, capacity, "Unsupported local model mode: %d", mode);
    return false;
  }
  if (!version || (strcmp(version, "1.12.37") != 0 && strcmp(version, "2.0.1") != 0)) {
    snprintf(error, capacity, "Unsupported sherpa-onnx ABI requested");
    return false;
  }
  if ((mode == ParakeetUnified || mode == Nemotron) && strcmp(version, "2.0.1") != 0) {
    snprintf(error, capacity, "This streaming model requires sherpa-onnx 2.0.1");
    return false;
  }
  return true;
}

static bool load_runtime(Runtime *r, const char *directory, const char *version,
    char *error, size_t capacity) {
  char path[4096];
  if (snprintf(path, sizeof(path), "%s/%s", directory,
      strcmp(version, "2.0.1") == 0 ? "libonnxruntime.dylib" : "libonnxruntime.1.23.2.dylib") >= (int)sizeof(path)) goto fail;
  r->ort = dlopen(path, RTLD_NOW | RTLD_GLOBAL);
  if (!r->ort) { snprintf(error, capacity, "ONNX Runtime: %s", dlerror()); goto fail; }
  if (snprintf(path, sizeof(path), "%s/libsherpa-onnx-c-api.dylib", directory) >= (int)sizeof(path)) goto fail;
  r->library = dlopen(path, RTLD_NOW | RTLD_LOCAL);
  if (!r->library) { snprintf(error, capacity, "sherpa-onnx: %s", dlerror()); goto fail; }
#define LOAD(name) \
  r->name = reinterpret_cast<decltype(r->name)>(dlsym(r->library, #name)); \
  if (!r->name) { snprintf(error, capacity, "Missing runtime symbol: %s", #name); goto fail; }
  FUNCTIONS(LOAD)
#undef LOAD
  try {
    const char *abi = r->SherpaOnnxGetVersionStr();
    if (!abi || strcmp(abi, version) != 0) {
      snprintf(error, capacity, "Unsupported sherpa-onnx ABI: %s (requires %s)", abi ? abi : "(missing)", version);
      return false;
    }
    return true;
  } CATCH_ERROR(error, capacity)
fail:
  if (!error[0]) snprintf(error, capacity, "Local runtime initialization failed");
  return false;
}

// Read only the recognized text and segment fields. JSON also serializes
// individual byte-BPE tokens, which can contain incomplete UTF-8 sequences.
struct OfflineResultView {
  const char *text;
  const float *starts;
  const float *durations;
  const char *const *texts;
  int32_t count;
};

extern "C" {
void vp_local_close(Runtime *r) { delete r; }
const char *vp_local_error(Runtime *r) { return r->error; }

Runtime *vp_gguf_open(const char *path, bool whisper, const char *language,
    char *error, size_t capacity) {
  try {
    if (!api.library) throw std::runtime_error("transcribe.cpp is not initialized");
    auto r = std::make_unique<Runtime>();
    r->gguf = std::make_unique<GgufRecognizer>();
    r->gguf->open(path, whisper, language);
    return r.release();
  } CATCH_ERROR(error, capacity)
  return nullptr;
}

Runtime *vp_local_open(const char *directory, const char *encoder,
    const char *decoder, const char *joiner, const char *tokens, const char *language,
    const char *version, int mode, bool subtitles, char *error, size_t capacity) {
  if (!check_runtime_configuration(version, mode, error, capacity)) return nullptr;
  if (mode >= ParakeetTdtV3 && (!joiner || !joiner[0])) {
    snprintf(error, capacity, "Transducer model requires a joiner");
    return nullptr;
  }
  Runtime *r = nullptr;
  try { r = new Runtime; } CATCH_ERROR(error, capacity)
  if (!r) return nullptr;
  if (!load_runtime(r, directory, version, error, capacity)) goto fail;
  try {
    if (mode == Paraformer || mode == ParakeetUnified || mode == Nemotron) {
      SherpaOnnxOnlineRecognizerConfig c = {};
      c.feat_config.sample_rate = 16000;
      c.feat_config.feature_dim = mode == Paraformer ? 80 : 128;
      if (mode == Paraformer) {
        c.model_config.paraformer.encoder = encoder;
        c.model_config.paraformer.decoder = decoder;
      } else {
        c.model_config.transducer.encoder = encoder;
        c.model_config.transducer.decoder = decoder;
        c.model_config.transducer.joiner = joiner;
        // Unified is selected by its dedicated streaming_model_type metadata;
        // NeMo multilingual decoding reads the encoder's prompt dictionary.
      }
      c.model_config.tokens = tokens;
      c.model_config.num_threads = 2;
      c.model_config.provider = "cpu";
      c.decoding_method = "greedy_search";
      c.enable_endpoint = 1;
      c.rule1_min_trailing_silence = 2.4f;
      c.rule2_min_trailing_silence = 1.2f;
      c.rule3_min_utterance_length = 20;
      r->online = r->SherpaOnnxCreateOnlineRecognizer(&c);
      if (!r->online) { snprintf(error, capacity, "Cannot load streaming ASR model"); goto fail; }
      r->stream = r->SherpaOnnxCreateOnlineStream(r->online);
      if (!r->stream) { snprintf(error, capacity, "Cannot create ASR stream"); goto fail; }
      if (mode == Nemotron) {
        // Set once at capture/retry creation; stream reset preserves options.
        r->SherpaOnnxOnlineStreamSetOption(r->stream, "language", language[0] ? language : "auto");
      }
    } else {
      OfflineConfigStorage storage;
      auto &c = storage.config;
      c.feat_config.sample_rate = 16000;
      c.feat_config.feature_dim = (mode == WhisperTurbo || mode == ParakeetTdtV3 || mode == ParakeetTdtV2) ? 128 : 80;
      if (mode == ParakeetTdtV3 || mode == ParakeetTdtV2) {
        c.model_config.transducer.encoder = encoder;
        c.model_config.transducer.decoder = decoder;
        c.model_config.transducer.joiner = joiner;
        c.model_config.model_type = "nemo_transducer";
      } else if (mode == SenseVoice) {
        c.model_config.sense_voice.model = encoder;
        c.model_config.sense_voice.language = language[0] ? language : "auto";
        c.model_config.sense_voice.use_itn = 1;
        c.model_config.model_type = "sense_voice";
      } else {
        // Tiny and Large v3 Turbo share the Whisper ABI; their distinct model
        // files (including Turbo's 128-bin features) are read from ONNX metadata.
        c.model_config.whisper.encoder = encoder;
        c.model_config.whisper.decoder = decoder;
        c.model_config.whisper.language = language;
        c.model_config.whisper.task = "transcribe";
        c.model_config.whisper.enable_segment_timestamps = subtitles;
        c.model_config.model_type = "whisper";
      }
      c.model_config.tokens = tokens;
      c.model_config.num_threads = 2;
      c.model_config.provider = "cpu";
      c.decoding_method = "greedy_search";
      r->offline = r->SherpaOnnxCreateOfflineRecognizer(&c);
      if (!r->offline) {
        const char *name = mode == SenseVoice ? "SenseVoice" :
            mode == ParakeetTdtV3 ? "Parakeet TDT v3" :
            mode == ParakeetTdtV2 ? "Parakeet TDT v2" :
            mode == WhisperTurbo ? "Whisper Large v3 Turbo" : "Whisper Tiny";
        snprintf(error, capacity, "Cannot load %s model", name);
        goto fail;
      }
    }
    return r;
  } CATCH_ERROR(error, capacity)
fail:
  if (!error[0]) snprintf(error, capacity, "Local runtime initialization failed");
  vp_local_close(r);
  return nullptr;
}
#define OPERATION(body) \
  try { body; } CATCH_ERROR(r->error, sizeof(r->error)) \
  return -1;
int vp_local_feed(Runtime *r, const float *samples, int32_t count) {
  OPERATION(r->SherpaOnnxOnlineStreamAcceptWaveform(r->stream, 16000, samples, count); return 0)
}
int vp_local_ready(Runtime *r) { OPERATION(return r->SherpaOnnxIsOnlineStreamReady(r->online, r->stream)) }
int vp_local_decode(Runtime *r) { OPERATION(r->SherpaOnnxDecodeOnlineStream(r->online, r->stream); return 0) }
int vp_local_endpoint(Runtime *r) { OPERATION(return r->SherpaOnnxOnlineStreamIsEndpoint(r->online, r->stream)) }
int vp_local_reset(Runtime *r) { OPERATION(r->SherpaOnnxOnlineStreamReset(r->online, r->stream); return 0) }
int vp_local_finish(Runtime *r) { OPERATION(r->SherpaOnnxOnlineStreamInputFinished(r->stream); return 0) }
char *vp_local_result(Runtime *r) {
  try {
    const char *json = r->SherpaOnnxGetOnlineStreamResultAsJson(r->online, r->stream);
    if (!json) return nullptr;
    char *copy = strdup(json);
    r->SherpaOnnxDestroyOnlineStreamResultJson(json);
    return copy;
  } CATCH_ERROR(r->error, sizeof(r->error))
  return nullptr;
}
const void *vp_local_offline(Runtime *r,
    const float *samples, int32_t count, OfflineResultView *view) {
  const SherpaOnnxOfflineStream *stream = nullptr;
  const SherpaOnnxOfflineRecognizerResult *result = nullptr;
  try {
    if (r->gguf) {
      char *text = r->gguf->decode(samples, count);
      *view = {text, nullptr, nullptr, nullptr, 0};
      return text;
    }
    stream = r->SherpaOnnxCreateOfflineStream(r->offline);
    if (!stream) return nullptr;
    r->SherpaOnnxAcceptWaveformOffline(stream, 16000, samples, count);
    r->SherpaOnnxDecodeOfflineStream(r->offline, stream);
    result = r->SherpaOnnxGetOfflineStreamResult(stream);
    if (result) {
      *view = {result->text, result->segment_timestamps, result->segment_durations,
               result->segment_texts_arr, result->segment_count};
    }
  } CATCH_ERROR(r->error, sizeof(r->error))
  if (stream) r->SherpaOnnxDestroyOfflineStream(stream);
  return result;
}
void vp_local_offline_release(Runtime *r, const void *result) {
  if (r->gguf) free(const_cast<void *>(result));
  else r->SherpaOnnxDestroyOfflineRecognizerResult(static_cast<const SherpaOnnxOfflineRecognizerResult *>(result));
}
void vp_local_free(char *text) { free(text); }
}
