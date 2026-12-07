//! POSIX `pthread_mutexattr_setprotocol(PTHREAD_PRIO_INHERIT)`.
#![allow(unsafe_code)]
use std::{
    cell::UnsafeCell,
    io,
    marker::PhantomData,
    mem::MaybeUninit,
    ops::{Deref, DerefMut},
    rc::Rc,
};

pub(crate) struct Shared<T> {
    // Allocate before initialization: a live pthread mutex must not move.
    raw: Box<UnsafeCell<MaybeUninit<libc::pthread_mutex_t>>>,
    value: UnsafeCell<T>,
}
// SAFETY: the mutex serializes all access to T; transfer requires T: Send.
unsafe impl<T: Send> Send for Shared<T> {}
unsafe impl<T: Send> Sync for Shared<T> {}
fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}
impl<T> Shared<T> {
    pub fn new(value: T) -> io::Result<Self> {
        let raw = Box::new(UnsafeCell::new(MaybeUninit::uninit()));
        let mut attr = MaybeUninit::<libc::pthread_mutexattr_t>::uninit();
        // SAFETY: attr and raw have valid stable storage. Destroy only initialized objects.
        unsafe {
            check(libc::pthread_mutexattr_init(attr.as_mut_ptr()))?;
            let result = check(libc::pthread_mutexattr_setprotocol(
                attr.as_mut_ptr(),
                libc::PTHREAD_PRIO_INHERIT,
            ))
            .and_then(|()| {
                check(libc::pthread_mutex_init(
                    (*raw.get()).as_mut_ptr(),
                    attr.as_ptr(),
                ))
            });
            libc::pthread_mutexattr_destroy(attr.as_mut_ptr());
            result?;
        }
        Ok(Self {
            raw,
            value: UnsafeCell::new(value),
        })
    }
    fn ptr(&self) -> *mut libc::pthread_mutex_t {
        // SAFETY: construction initialized the mutex at this stable address.
        unsafe { (*self.raw.get()).as_mut_ptr() }
    }
    pub fn lock(&self) -> Guard<'_, T> {
        // SAFETY: the mutex remains alive while self is borrowed.
        check(unsafe { libc::pthread_mutex_lock(self.ptr()) }).expect("audio PI mutex lock");
        Guard {
            owner: self,
            thread: PhantomData,
        }
    }
}
impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        // SAFETY: exclusive ownership means no guards or waiters remain.
        let code = unsafe { libc::pthread_mutex_destroy(self.ptr()) };
        if code != 0 {
            std::process::abort();
        }
    }
}
pub(crate) struct Guard<'a, T> {
    owner: &'a Shared<T>,
    thread: PhantomData<Rc<()>>,
}
impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard holds the mutex for this reference's lifetime.
        unsafe { &*self.owner.value.get() }
    }
}
impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this guard exclusively holds the mutex.
        unsafe { &mut *self.owner.value.get() }
    }
}
impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: only the acquiring thread can own this !Send guard.
        if unsafe { libc::pthread_mutex_unlock(self.owner.ptr()) } != 0 {
            std::process::abort();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_state_is_serialized_and_unlocks_after_panic() {
        let shared = Shared::new(0).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let state = &shared;
                scope.spawn(move || {
                    for _ in 0..1000 {
                        *state.lock() += 1;
                    }
                });
            }
        });
        assert_eq!(*shared.lock(), 4000);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut held = shared.lock();
            *held += 1;
            panic!("unlock");
        }));
        assert_eq!(*shared.lock(), 4001);
    }
}
