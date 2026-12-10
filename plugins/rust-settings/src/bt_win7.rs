//! Windows 7 build of `bt`: there is no WinRT `Windows.Devices.Radios` / `Devices.Enumeration` here, so the
//! Bluetooth page reports no adapter and the switches stay disabled. Same public API as `bt.rs`.
#[derive(Clone, Debug, PartialEq)]
pub struct Dev {
    pub id: String,
    pub name: String,
    pub connected: bool,
}

#[derive(Default, Clone)]
pub struct State {
    pub bt: Option<bool>, // a Bluetooth radio: on or off; None without one
    pub air: Option<bool>, // every radio is off
    pub paired: Vec<Dev>,
    pub nearby: Vec<Dev>,
    pub scanning: bool,
    pub note: String, // the outcome of the last pairing / removal
}

pub fn state() -> State {
    State::default()
}

pub fn refresh(done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn set_bluetooth(_on: bool, done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn set_airplane(_on: bool, done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn scan(done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn pair(_id: String, done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn unpair(_id: String, done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn take_note() -> Option<String> {
    None
}
