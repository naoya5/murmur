mod coverage;
mod detector;
mod policy;
mod teardown;
use detector::{Detector, Metrics};
use policy::{Instance, Resolution, Session};
use teardown::{Ack, assess};

// SAFETY: the harness exclusively owns opaque Box pointers. Synchronous policy calls stay on
// its control thread; detector calls stay on one HAL callback thread, and only acknowledged
// callback quiescence permits reading/freeing the detector. No samples cross into files.
#[unsafe(no_mangle)]
pub extern "C" fn session_select(g: u64, instance: Instance) -> *mut Session {
    Session::select(g, instance).map_or(std::ptr::null_mut(), |s| Box::into_raw(Box::new(s)))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn session_resolve(s: *mut Session, g: u64, facts: Resolution) -> u32 {
    unsafe { s.as_mut() }
        .and_then(|s| s.resolve(g, facts))
        .unwrap_or(0)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn session_observe(
    s: *mut Session,
    g: u64,
    facts: Resolution,
    readback: bool,
    positive: bool,
) -> bool {
    unsafe { s.as_mut() }.is_some_and(|s| s.observe(g, facts, readback, positive))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn session_fence(s: *mut Session, g: u64) -> bool {
    unsafe { s.as_mut() }.is_some_and(|s| s.fence(g))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn session_finish(s: *mut Session, g: u64, ok: bool) -> bool {
    unsafe { s.as_mut() }.is_some_and(|s| s.finish(g, ok))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn session_free(s: *mut Session) {
    if !s.is_null() {
        drop(unsafe { Box::from_raw(s) });
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn close_assessment(stop: u32, io: u32, aggregate: u32, tap: u32) -> u32 {
    let result = assess(
        Ack::from_raw(stop),
        Ack::from_raw(io),
        Ack::from_raw(aggregate),
        Ack::from_raw(tap),
    );
    u32::from(result.callbacks_quiesced) | (u32::from(result.all_closed) << 1)
}
#[unsafe(no_mangle)]
pub extern "C" fn detector_new(rate: u32, channels: u32) -> *mut Detector {
    Detector::new(rate, channels as usize)
        .map_or(std::ptr::null_mut(), |s| Box::into_raw(Box::new(s)))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn detector_push(d: *mut Detector, samples: *const f32, len: usize) {
    if let Some(d) = unsafe { d.as_mut() } {
        if samples.is_null() || len > 1_536_000 || !samples.is_aligned() {
            d.metrics.invalid = 1;
            return;
        }
        d.push(unsafe { std::slice::from_raw_parts(samples, len) });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn detector_finish(d: *mut Detector) -> Metrics {
    if d.is_null() {
        return Metrics {
            invalid: 1,
            ..Metrics::default()
        };
    }
    unsafe { Box::from_raw(d) }.into_metrics()
}

#[unsafe(no_mangle)]
pub extern "C" fn qualifies_coverage(facts: coverage::Coverage) -> bool {
    coverage::qualifies(facts)
}
