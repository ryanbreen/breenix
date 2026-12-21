//! Scheduling, I/O priorities, affinity, and the real-time clock, now in
//! bu_sys::klog. Kept under these names for btest and lsclocks.
pub use bu_sys::klog::{
    ioprio, rtc_read, rtc_set, sched_getaffinity, sched_getparam, sched_getscheduler,
    sched_priority_range, sched_rr_get_interval, sched_setaffinity, sched_setparam,
    sched_setscheduler, RtcTime,
};
