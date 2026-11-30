use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // The crate's `psychoscript.d.ts` is a link to the repository's, as its LICENSE is: a package holds the file
    // itself. A checkout without symbolic links has the link's path there instead, and reads the repository's file.
    let linked_path = manifest.join("psychoscript.d.ts");
    let root_path = manifest.join("../../../psychoscript.d.ts");
    let extra_path = manifest.join("src/typed-arrays.d.ts");

    // Rust's ArrayBuffer exposes `byteLength` and `slice`, not the ES2024 resizable/transfer getters.
    let needle = "interface ArrayBuffer {\n";
    let (base_path, base) = [linked_path, root_path]
        .into_iter()
        .find_map(|path| {
            let text = fs::read_to_string(&path).ok()?;
            text.contains(needle).then_some((path, text))
        })
        .expect("psychoscript.d.ts");
    let extra = fs::read_to_string(&extra_path).expect("src/typed-arrays.d.ts");
    println!("cargo:rerun-if-changed={}", base_path.display());
    println!("cargo:rerun-if-changed={}", extra_path.display());

    let start = base.find(needle).expect("interface ArrayBuffer");
    let body_start = start + needle.len();
    let end = body_start + base[body_start..].find("\n}\n").expect("ArrayBuffer end");

    let mut kept = String::new();
    let mut chunk = String::new();
    for line in base[body_start..end].lines() {
        chunk.push_str(line);
        chunk.push('\n');
        if line.trim_end().ends_with(';') {
            let trim = line.trim_start();
            if !trim.starts_with("get maxByteLength(")
                && !trim.starts_with("get resizable(")
                && !trim.starts_with("get detached(")
            {
                kept.push_str(&chunk);
            }
            chunk.clear();
        }
    }
    kept.push_str(&chunk);
    if kept.ends_with('\n') {
        kept.pop();
    }

    let mut out = String::with_capacity(base.len() + extra.len() + 2);
    out.push_str(&base[..body_start]);
    out.push_str(&kept);
    out.push_str(&base[end..]);
    out.push('\n');
    out.push_str(&extra);

    let dest = PathBuf::from(env::var("OUT_DIR").unwrap()).join("psychoscript.d.ts");
    fs::write(dest, out).expect("write generated psychoscript.d.ts");
}
