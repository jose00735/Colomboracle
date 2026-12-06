// Embeds the files to install. tools/build-installer.ps1 sets COLOMBO_PAYLOAD_DIR to a
// folder holding Colomboracle.exe, colombo-models.exe and models.toml. Without it the
// setup builds but refuses to install (useful for plain `cargo build`).
use std::fmt::Write as _;
use std::path::PathBuf;

const FILES: [&str; 3] = ["Colomboracle.exe", "colombo-models.exe", "models.toml"];

fn main() {
    println!("cargo:rerun-if-env-changed=COLOMBO_PAYLOAD_DIR");
    let mut src = String::from("pub static PAYLOAD: &[(&str, &[u8])] = &[\n");
    if let Ok(dir) = std::env::var("COLOMBO_PAYLOAD_DIR") {
        let dir = PathBuf::from(dir).canonicalize().expect("COLOMBO_PAYLOAD_DIR");
        for f in FILES {
            let p = dir.join(f);
            assert!(p.is_file(), "payload file missing: {}", p.display());
            println!("cargo:rerun-if-changed={}", p.display());
            writeln!(src, "    ({f:?}, include_bytes!({:?})),", p.display().to_string()).unwrap();
        }
    }
    src.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("payload.rs");
    std::fs::write(out, src).unwrap();
}
