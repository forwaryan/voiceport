// Pinned transcribe.cpp C ABI. Each recognizer owns one model and one session.
#include "transcribe.h"
#include <stdexcept>
#include <string>

#define TRANSCRIBE_FUNCTIONS(X) \
  X(version) X(status_string) X(log_set) X(backend_init_params_init) \
  X(init_backends_ex) X(backend_available) X(model_load_params_init) \
  X(model_load_file) X(model_free) X(model_arch_string) X(model_variant_string) \
  X(session_params_init) X(session_init) X(session_free) X(run_params_init) \
  X(run) X(was_truncated) X(full_text)

struct TranscribeApi {
  void *library = nullptr;
#define DECLARE(name) decltype(&transcribe_##name) name = nullptr;
  TRANSCRIBE_FUNCTIONS(DECLARE)
#undef DECLARE
  ~TranscribeApi() { if (library) dlclose(library); }

  void check(transcribe_status status) const {
    if (status != TRANSCRIBE_OK) throw std::runtime_error(status_string(status));
  }
};

// Backend registration and the log callback are process-wide. The Rust caller
// serializes initialization, publishes success once, then removes staged files.
static TranscribeApi api;
extern "C" bool vp_gguf_init(const char *directory, char *error, size_t capacity) {
  try {
    TranscribeApi candidate;
    candidate.library = dlopen((std::string(directory) + "/libtranscribe.dylib").c_str(),
                               RTLD_NOW | RTLD_LOCAL);
    if (!candidate.library) throw std::runtime_error("cannot load transcribe.cpp and ggml libraries");
#define LOAD_TRANSCRIBE(name) \
    candidate.name = reinterpret_cast<decltype(candidate.name)>(dlsym(candidate.library, "transcribe_" #name)); \
    if (!candidate.name) throw std::runtime_error("missing transcribe_" #name);
    TRANSCRIBE_FUNCTIONS(LOAD_TRANSCRIBE)
#undef LOAD_TRANSCRIBE
    if (strcmp(candidate.version(), TRANSCRIBE_VERSION))
      throw std::runtime_error("transcribe.cpp version mismatch");
    candidate.log_set([](transcribe_log_level, const char *, void *) {}, nullptr);
    transcribe_backend_init_params params;
    candidate.backend_init_params_init(&params);
    params.artifact_dir = directory;
    params.allowed_backends = TRANSCRIBE_BACKEND_MASK_CPU;
    candidate.check(candidate.init_backends_ex(&params));
    if (!candidate.backend_available(TRANSCRIBE_BACKEND_CPU))
      throw std::runtime_error("CPU backend unavailable");
    api = candidate;
    candidate.library = nullptr;
    return true;
  } CATCH_ERROR(error, capacity)
  return false;
}
#undef TRANSCRIBE_FUNCTIONS

struct GgufRecognizer {
  transcribe_model *model = nullptr;
  transcribe_session *session = nullptr;
  std::string language;

  ~GgufRecognizer() {
    if (session) api.session_free(session);
    if (model) api.model_free(model);
  }

  void open(const char *path, bool whisper, const char *hint) {
    language = hint;
    transcribe_model_load_params load;
    api.model_load_params_init(&load);
    load.backend = TRANSCRIBE_BACKEND_CPU;
    // Orca owns the file and may remove or truncate it during dictation.
    load.no_mmap = true;
    api.check(api.model_load_file(path, &load, &model));
    if (strcmp(api.model_arch_string(model), whisper ? "whisper" : "sensevoice") ||
        strcmp(api.model_variant_string(model), whisper ? "whisper-tiny" : "sensevoice-small"))
      throw std::runtime_error("unexpected GGUF architecture or variant");
    transcribe_session_params params;
    api.session_params_init(&params);
    params.n_threads = 2;
    api.check(api.session_init(model, &params, &session));
  }

  char *decode(const float *samples, int32_t count) {
    transcribe_run_params params;
    api.run_params_init(&params);
    params.language = language.empty() ? nullptr : language.c_str();
    api.check(api.run(session, samples, count, &params));
    if (api.was_truncated(session)) throw std::runtime_error("GGUF transcript truncated");
    const char *text = api.full_text(session);
    return text ? strdup(text) : nullptr;
  }
};
