//! sched(7): per-thread `SCHED_RR`; `RLIMIT_RTPRIO` grants a bounded allowance.
#![allow(unsafe_code)]
use std::{cell::Cell, io, marker::PhantomData, rc::Rc};

const AUDIO_PRIORITY: i32 = 10;
const PRESENTATION_PRIORITY: i32 = 5;
thread_local! {
    static PRESENTATION_DENIED: Cell<bool> = const { Cell::new(false) };
    static PRESENTATION_REPORTED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy)]
struct Policy {
    kind: i32,
    param: libc::sched_param,
}
impl Policy {
    fn current() -> io::Result<Self> {
        let mut param = libc::sched_param { sched_priority: 0 };
        // SAFETY: pid zero selects this thread; param is writable for the call.
        let kind = unsafe { libc::sched_getscheduler(0) };
        if kind < 0 || unsafe { libc::sched_getparam(0, &raw mut param) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { kind, param })
    }
    fn apply(self) -> io::Result<()> {
        // SAFETY: the parameter is initialized and lives through the call.
        if unsafe { libc::sched_setscheduler(0, self.kind, &raw const self.param) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    fn already_at_least(self, priority: i32) -> bool {
        matches!(self.kind, libc::SCHED_FIFO | libc::SCHED_RR)
            && self.param.sched_priority >= priority
    }
}
fn rr(priority: i32) -> Policy {
    Policy {
        kind: libc::SCHED_RR,
        param: libc::sched_param {
            sched_priority: priority,
        },
    }
}

pub(crate) fn promote_audio() {
    let result = Policy::current().and_then(|old| {
        if !old.already_at_least(AUDIO_PRIORITY) {
            rr(AUDIO_PRIORITY).apply()?;
        }
        Policy::current()
    });
    match result {
        Ok(active) => crate::diagnostic_log!(
            "scheduling audio policy={} priority={} tid={}",
            active.kind,
            active.param.sched_priority,
            // SAFETY: gettid has no pointer arguments or preconditions.
            unsafe { libc::gettid() }
        ),
        Err(error) => crate::diagnostic_log!(
            "scheduling audio unavailable: {error}; retaining current scheduling"
        ),
    }
}

/// Restores the caller's exact policy, including on error or unwind.
/// Rc marks this guard !Send and !Sync: only its originating thread may drop it.
pub(crate) struct PresentationGuard(Option<Policy>, PhantomData<Rc<()>>);
impl PresentationGuard {
    pub fn enter() -> Self {
        if PRESENTATION_DENIED.get() {
            return Self(None, PhantomData);
        }
        let result = Policy::current().and_then(|old| {
            if old.already_at_least(PRESENTATION_PRIORITY) {
                return Ok(None);
            }
            rr(PRESENTATION_PRIORITY).apply()?;
            Ok(Some(old))
        });
        match result {
            Ok(old) => Self(old, PhantomData),
            Err(error) => {
                PRESENTATION_DENIED.set(true);
                crate::diagnostic_log!(
                    "scheduling presentation unavailable: {error}; retaining ordinary scheduling"
                );
                Self(None, PhantomData)
            }
        }
    }
}
impl Drop for PresentationGuard {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            // Continuing at an unintended RT priority is not a safe fallback.
            if old.apply().is_err() {
                std::process::abort();
            }
            if !PRESENTATION_REPORTED.replace(true) {
                crate::diagnostic_log!(
                    "scheduling presentation scoped_policy=RR priority={PRESENTATION_PRIORITY} restore_policy={} restore_priority={}",
                    old.kind,
                    old.param.sched_priority
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_scopes_restore_policy_on_unwind() {
        let before = Policy::current().unwrap();
        let reached_unwind = Cell::new(false);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let outer = PresentationGuard::enter();
            let active = Policy::current().unwrap();
            if outer.0.is_some() {
                assert_eq!(active.kind, libc::SCHED_RR);
                assert_eq!(active.param.sched_priority, PRESENTATION_PRIORITY);
            }
            {
                let _inner = PresentationGuard::enter();
            }
            assert_eq!(Policy::current().unwrap().kind, active.kind);
            reached_unwind.set(true);
            panic!("exercise scope restoration");
        }));
        assert!(reached_unwind.get());
        let after = Policy::current().unwrap();
        assert_eq!(after.kind, before.kind);
        assert_eq!(after.param.sched_priority, before.param.sched_priority);
    }
}
