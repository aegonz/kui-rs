use criterion::{Criterion, criterion_group, criterion_main};
use kui::state::Observable;
use kui_coordination::{FeatureRegistry, ScopeKey};

// A tiny feature defined via the PUBLIC API only (test_support is cfg(test), unavailable here).
mod fixture {
    use kui::state::Observable;
    use kui_coordination::{Cx, Feature, Outcome, Role, ScopeKey, SharedState};

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub enum R {
        A,
    }
    impl Role for R {}

    #[derive(Clone, PartialEq)]
    pub enum S {
        Idle,
        Active,
    }

    pub enum E {
        Toggle,
    }

    #[derive(Clone, PartialEq)]
    pub enum Eff {
        Ping,
    }

    pub struct Sh {
        pub n: Observable<i64>,
    }
    impl SharedState for Sh {
        fn new() -> Self {
            Self {
                n: Observable::new(0),
            }
        }
    }

    pub struct F;
    impl Feature for F {
        type State = S;
        type Event = E;
        type Effect = Eff;
        type Shared = Sh;
        type Role = R;

        fn initial(_scope: ScopeKey) -> S {
            S::Idle
        }

        fn reduce(state: &S, _event: &E, _cx: &Cx<Self>) -> Outcome<Self> {
            match state {
                S::Idle => Outcome::goto(S::Active).emit(R::A, Eff::Ping),
                S::Active => Outcome::goto(S::Idle).emit(R::A, Eff::Ping),
            }
        }
    }
}
use fixture::{Eff, F, R};

fn bench_shared_publish(c: &mut Criterion) {
    let reg = FeatureRegistry::new();
    let p = reg.join::<F, _>(ScopeKey::from_raw(1), R::A, |_e: &Eff| {});
    let mut i = 0i64;
    c.bench_function("shared_publish", |b| {
        b.iter(|| {
            i += 1;
            p.shared().n.set(i);
        });
    });
}

fn bench_reduce_apply(c: &mut Criterion) {
    let reg = FeatureRegistry::new();
    let p = reg.join::<F, _>(ScopeKey::from_raw(1), R::A, |_e: &Eff| {});
    c.bench_function("reduce_apply", |b| {
        b.iter(|| {
            p.send(fixture::E::Toggle);
        });
    });
}

fn bench_join_leave(c: &mut Criterion) {
    let reg = FeatureRegistry::new();
    c.bench_function("join_leave", |b| {
        b.iter(|| {
            let p = reg.join::<F, _>(ScopeKey::from_raw(2), R::A, |_e: &Eff| {});
            drop(p);
        });
    });
}

fn bench_baseline_observable(c: &mut Criterion) {
    let o = Observable::new(0i64);
    let mut i = 0i64;
    c.bench_function("baseline_observable_set", |b| {
        b.iter(|| {
            i += 1;
            o.set(i);
        });
    });
}

criterion_group!(
    benches,
    bench_shared_publish,
    bench_reduce_apply,
    bench_join_leave,
    bench_baseline_observable
);
criterion_main!(benches);
