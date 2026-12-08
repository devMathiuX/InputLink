//! Raise the current thread's scheduling priority for hot threads.

/// Outcome of [`boost_current_thread`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boost {
    /// Real-time class (Linux `SCHED_FIFO`, Windows `TIME_CRITICAL`+MMCSS).
    Realtime,
    /// Elevated but not real-time (nice -10, QoS user-interactive…).
    Elevated,
    /// No change (missing permission).
    Unchanged,
}

/// Best-effort priority boost. Never fails, never panics.
pub fn boost_current_thread(realtime: bool) -> Boost {
    imp::boost(realtime)
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Boost;

    pub fn boost(realtime: bool) -> Boost {
        if realtime {
            let param = libc::sched_param { sched_priority: 50 };
            // SAFETY: pthread_self() is always valid for the calling thread and
            // `param` is a fully initialized sched_param on the stack.
            let rc = unsafe {
                libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param)
            };
            if rc == 0 {
                return Boost::Realtime;
            }
        }
        // SAFETY: gettid has no preconditions.
        let tid = unsafe { libc::gettid() };
        // SAFETY: setpriority on our own tid; only reads its arguments.
        let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, -10) };
        if rc == 0 {
            Boost::Elevated
        } else {
            Boost::Unchanged
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    pub use crate::windows::boost;
}

#[cfg(target_os = "macos")]
mod imp {
    pub use crate::macos::boost;
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod imp {
    use super::Boost;
    pub fn boost(_realtime: bool) -> Boost {
        Boost::Unchanged
    }
}
