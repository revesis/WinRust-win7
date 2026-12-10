//! Windows 7 build of `hotspot`: WinRT `Windows.Networking.NetworkOperators` (tethering) does not exist here.
//! Same public API as `hotspot.rs`; the page shows the hotspot as unavailable.
#[derive(Default, Clone)]
pub struct State {
    pub on: Option<bool>, // None: no internet connection to share (or no Wi-Fi adapter that can host one)
    pub ssid: String,
    pub pass: String,
    pub note: String, // why the last change failed
}

pub fn state() -> State {
    State {
        note: "Mobile hotspot requires Windows 10".into(),
        ..Default::default()
    }
}

pub fn refresh(done: impl FnOnce() + Send + 'static) {
    done();
}

pub fn set(_on: bool, done: impl FnOnce() + Send + 'static) {
    done();
}

/// Network name: 1 to 32 bytes.
pub fn valid_ssid(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 32
}

/// WPA2 passphrase: 8 to 63 printable ASCII characters.
pub fn valid_pass(s: &str) -> bool {
    (8..=63).contains(&s.len()) && s.bytes().all(|b| (0x20..0x7F).contains(&b))
}

pub fn configure(_ssid: Option<String>, _pass: Option<String>, done: impl FnOnce() + Send + 'static) {
    done();
}
