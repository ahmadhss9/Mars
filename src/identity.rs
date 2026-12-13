use windows::core::{w, PCWSTR};

pub const NAME: &str = "MARS";
pub const NAME_WIDE: PCWSTR = w!("MARS");
pub const APP_USER_MODEL_ID: PCWSTR = w!("ahmadhss9.MARS");
pub const INSTANCE_MUTEX: PCWSTR = w!("Local\\MARS.SingleInstance");
pub const NOTCH_CLASS: PCWSTR = w!("MARSNotch");

pub fn is_notch_class(class: &str) -> bool {
    // The class is short ASCII and the window API returns a case-preserving string.
    class == "MARSNotch"
}
