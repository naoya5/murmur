#ifndef MURMUR_APP_SOURCE_PURE_H
#define MURMUR_APP_SOURCE_PURE_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
typedef struct { int32_t pid; uint64_t started_seconds, started_micros; uint32_t fixture; } Instance;
typedef struct { Instance instance; uint32_t object; int32_t reverse_pid; uint32_t reverse_fixture, path_matches; } Resolution;
typedef struct {
    uint64_t frames, windows, markers_a, markers_b, tone_windows_a, tone_windows_b;
    double peak_window_rms;
    uint32_t invalid;
} Metrics;
typedef struct { uint64_t frames, first_tone_frames, second_tone_frames; } OutputDelta;
typedef struct { uint32_t rate, exit_case; double expected_seconds, max_gap_seconds; uint64_t capture_frames;
    double total_gap_seconds, total_overlap_seconds; OutputDelta target, other; uint32_t target_on, other_on; } Coverage;
bool qualifies_coverage(Coverage);
typedef struct Session Session;
typedef struct Detector Detector;
Session *session_select(uint64_t, Instance);
uint32_t session_resolve(Session *,uint64_t,Resolution);
bool session_observe(Session *,uint64_t,Resolution,bool,bool);
bool session_fence(Session *,uint64_t);
bool session_finish(Session *,uint64_t,bool);
void session_free(Session *);
uint32_t close_assessment(uint32_t,uint32_t,uint32_t,uint32_t);
Detector *detector_new(uint32_t,uint32_t);
void detector_push(Detector *,const float *,size_t);
Metrics detector_finish(Detector *);
_Static_assert(sizeof(Instance)==32 && sizeof(Resolution)==48 && sizeof(Metrics)==64 && sizeof(Coverage)==104,"FFI ABI");
#endif
