//! Toy features used by unit tests across modules.
#![allow(dead_code)]

use kui::state::Observable;

use crate::feature::{Cx, Feature, Outcome, Role, SharedState};
use crate::scope::ScopeKey;

// ---- Switch: Off <-> On, notifies an Observer role on each flip ----

/// Roles for [`Switch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchRole {
    Controller,
    Observer,
}
impl Role for SwitchRole {}

/// The two positions a [`Switch`] can occupy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchState {
    Off,
    On,
}

/// Events that drive a [`Switch`].
pub enum SwitchEvent {
    TurnOn,
    TurnOff,
}

/// Effects emitted by a [`Switch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchEffect {
    Notify(bool),
}

/// Shared surface for [`Switch`]: a flip counter.
pub struct SwitchShared {
    pub flips: Observable<u32>,
}
impl SharedState for SwitchShared {
    fn new() -> Self {
        Self {
            flips: Observable::new(0),
        }
    }
}

/// A toy on/off feature that notifies an `Observer` on each flip.
pub struct Switch;
impl Feature for Switch {
    type State = SwitchState;
    type Event = SwitchEvent;
    type Effect = SwitchEffect;
    type Shared = SwitchShared;
    type Role = SwitchRole;

    fn initial(_scope: ScopeKey) -> Self::State {
        SwitchState::Off
    }

    fn reduce(state: &Self::State, event: &Self::Event, _cx: &Cx<Self>) -> Outcome<Self> {
        match (state, event) {
            (SwitchState::Off, SwitchEvent::TurnOn) => Outcome::goto(SwitchState::On)
                .emit(SwitchRole::Observer, SwitchEffect::Notify(true)),
            (SwitchState::On, SwitchEvent::TurnOff) => Outcome::goto(SwitchState::Off)
                .emit(SwitchRole::Observer, SwitchEffect::Notify(false)),
            _ => Outcome::stay(),
        }
    }

    fn required_roles(state: &Self::State) -> &'static [Self::Role] {
        match state {
            SwitchState::On => &[SwitchRole::Controller],
            SwitchState::Off => &[],
        }
    }
}

// ---- Looper: every Tick emits an effect; used to test the cascade budget. ----

/// Roles for [`Looper`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LooperRole {
    Echo,
}
impl Role for LooperRole {}

/// State for [`Looper`]: a tick counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LooperState {
    pub ticks: u32,
}

/// The single event a [`Looper`] accepts.
pub struct LooperEvent;

/// The effect a [`Looper`] emits on every event.
pub struct LooperEffect;

/// Shared surface for [`Looper`]: none.
pub struct LooperShared;
impl SharedState for LooperShared {
    fn new() -> Self {
        Self
    }
}

/// A toy feature that emits an effect on every event, to test the cascade budget.
pub struct Looper;
impl Feature for Looper {
    type State = LooperState;
    type Event = LooperEvent;
    type Effect = LooperEffect;
    type Shared = LooperShared;
    type Role = LooperRole;

    fn initial(_scope: ScopeKey) -> Self::State {
        LooperState { ticks: 0 }
    }

    fn reduce(state: &Self::State, _event: &Self::Event, _cx: &Cx<Self>) -> Outcome<Self> {
        Outcome::goto(LooperState {
            ticks: state.ticks + 1,
        })
        .emit(LooperRole::Echo, LooperEffect)
    }
}
