//! F-597: an app tests its own `classify` (its retry policy, KA1) with no
//! link: a context made with `ClassifyCx::at`, its jitter drawn from a
//! seed, the offline mark read back with `is_offline`.

use std::time::{Duration, Instant};

use kui_tokio::link::{ClassifyCx, End, Retry, Stage};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// The app's error.
#[derive(Debug)]
struct Refused;

/// An app's policy: a refused connect looks offline and waits a jittered
/// 1 to 2 s; a stream that finishes after a healthy minute reopens at
/// once; a timeout stops the link; anything else backs off.
fn policy(end: &End<'_, Refused>, cx: &mut ClassifyCx) -> Retry {
    match end {
        End::Refused(_) => {
            cx.offline();
            Retry::After(cx.jitter(secs(1), secs(2)))
        }
        End::Finished if cx.attempt() == 0 && cx.live_for() >= secs(60) => Retry::Now,
        End::TimedOut(_) => Retry::Stop(7),
        _ => Retry::Backoff,
    }
}

#[test]
fn an_app_tests_its_classify_with_no_link() {
    let t0 = Instant::now();
    let mut cx = ClassifyCx::at(t0, 0, Duration::ZERO, 7);
    assert!(!cx.is_offline());
    assert_eq!(
        (cx.now(), cx.attempt(), cx.live_for()),
        (t0, 0, Duration::ZERO)
    );
    let Retry::After(wait) = policy(&End::Refused(&Refused), &mut cx) else {
        panic!("a refused connect waits");
    };
    assert!(cx.is_offline(), "a refused connect looks offline");
    assert!((secs(1)..=secs(2)).contains(&wait), "{wait:?}");
    // The same seed draws the same wait.
    let mut again = ClassifyCx::at(t0, 0, Duration::ZERO, 7);
    assert_eq!(
        policy(&End::Refused(&Refused), &mut again),
        Retry::After(wait)
    );

    let mut healthy = ClassifyCx::at(t0, 0, secs(61), 7);
    assert_eq!(policy(&End::Finished, &mut healthy), Retry::Now);
    assert!(!healthy.is_offline());
    // Past attempt 0 the same healthy minute backs off.
    let mut retried = ClassifyCx::at(t0, 3, secs(61), 7);
    assert_eq!(retried.attempt(), 3);
    assert_eq!(policy(&End::Finished, &mut retried), Retry::Backoff);
    let mut timed_out = ClassifyCx::at(t0, 0, Duration::ZERO, 7);
    assert_eq!(
        policy(&End::TimedOut(Stage::Open), &mut timed_out),
        Retry::Stop(7)
    );
}
