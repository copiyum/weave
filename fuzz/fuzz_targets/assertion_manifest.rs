#![no_main]

use libfuzzer_sys::fuzz_target;
use weave_core::parse_model_assertions;

fuzz_target!(|data: &[u8]| {
    if let Ok(source) = std::str::from_utf8(data) {
        let _ = parse_model_assertions(source);
    }
});
