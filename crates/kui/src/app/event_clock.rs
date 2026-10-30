//! The OS time of an input event.

#[cfg(test)]
mod tests {
    /// `NSEvent.timestamp` counts seconds since boot on the clock
    /// `NSProcessInfo.systemUptime` reads. The clock maps it through
    /// `HostClock`, which reads `CACurrentMediaTime`. If both read one
    /// clock, an uptime read lies inside a bracket of two media-time reads,
    /// give or take the 1 ms the rounding and the call cost allow.
    #[cfg(target_os = "macos")]
    #[test]
    fn system_uptime_and_media_time_share_one_clock() {
        use kui_frame::vsync::macos::host_time::{host_now_ns, secs_to_host_ns};
        use objc2_foundation_03::NSProcessInfo;

        const SLACK_NS: u64 = 1_000_000;
        let before = host_now_ns();
        let uptime = secs_to_host_ns(NSProcessInfo::processInfo().systemUptime());
        let after = host_now_ns();
        assert!(
            uptime + SLACK_NS >= before && uptime <= after + SLACK_NS,
            "systemUptime {uptime} ns outside the media-time bracket [{before}, {after}] ns"
        );
    }
}
