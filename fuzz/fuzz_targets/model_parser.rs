#![no_main]

use libfuzzer_sys::fuzz_target;
use weave_core::compile_model;

fuzz_target!(|data: &[u8]| {
    if let Ok(source) = std::str::from_utf8(data) {
        let _ = compile_model(source);
    }
});
