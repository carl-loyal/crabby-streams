use std::path::PathBuf;
use std::{env, fs};

fn main() {
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let code = format!(
        "pub const PROFILE: ::wreq_util::Profile = ::wreq_util::Profile::{};\n",
        crabby_config::HTTP_EMULATION
    );
    fs::write(output.join("profile.rs"), code).expect("write the emulation profile");
}
