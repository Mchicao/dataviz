use std::path::{Path, PathBuf};
use std::{env, error::Error, fs};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DUCKDB_LIB_DIR");
    if env::var_os("CARGO_FEATURE_BUNDLED_DUCKDB").is_some() {
        return Ok(());
    }
    let windows = env::var("CARGO_CFG_TARGET_OS")? == "windows";
    let name = if windows {
        "duckdb.dll"
    } else {
        "libduckdb.so"
    };
    let Some(library) = env::var_os("DUCKDB_LIB_DIR")
        .map(|folder| PathBuf::from(folder).join(name))
        .filter(|path| path.is_file())
    else {
        return Err("DuckDB library not found: run scripts/dev/fetch_duckdb.sh and call cargo from rust/, or enable the bundled-duckdb feature".into());
    };
    println!("cargo:rerun-if-changed={}", library.display());
    if windows {
        let output = PathBuf::from(env::var("OUT_DIR")?);
        let profile = output
            .ancestors()
            .find(|path| path.file_name().is_some_and(|name| name == "build"))
            .and_then(Path::parent)
            .ok_or("unexpected target directory layout")?;
        let copy = profile.join(name);
        let source = fs::metadata(&library)?;
        if fs::metadata(&copy).is_ok_and(|data| data.len() == source.len()) {
            return Ok(());
        }
        fs::copy(&library, copy)?;
    }
    Ok(())
}
