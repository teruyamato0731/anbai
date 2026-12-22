use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command) {
    let status = command.status().expect("could not start C build tool");
    assert!(status.success(), "C parser bridge build failed");
}

fn main() {
    println!("cargo:rerun-if-changed=native/parser.c");
    println!("cargo:rerun-if-changed=native/files.c");
    println!("cargo:rerun-if-env-changed=AMENT_PREFIX_PATH");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
    let prefixes = env::var_os("AMENT_PREFIX_PATH").expect("source the ROS environment");
    let prefix = env::split_paths(&prefixes)
        .find(|p| {
            p.join("include/rcl_yaml_param_parser/rcl_yaml_param_parser/parser.h")
                .is_file()
        })
        .expect("ROS YAML parser headers not found");
    let rcutils = env::split_paths(&prefixes)
        .find(|p| p.join("include/rcutils/rcutils/allocator.h").is_file())
        .expect("ROS rcutils headers not found");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let object = out.join("parser.o");
    run(
        Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
            .args([
                "-std=c11",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-fPIC",
                "-c",
                "native/parser.c",
            ])
            .arg("-I")
            .arg(prefix.join("include/rcl_yaml_param_parser"))
            .arg("-I")
            .arg(rcutils.join("include/rcutils"))
            .arg("-o")
            .arg(&object),
    );
    let files = out.join("files.o");
    run(
        Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
            .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-fPIC", "-c", "native/files.c"])
            .arg("-o").arg(&files),
    );
    run(
        Command::new(env::var_os("AR").unwrap_or_else(|| "ar".into()))
            .arg("rcs")
            .arg(out.join("libanbai_read_bridge.a"))
            .arg(&object).arg(&files),
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!(
        "cargo:rustc-link-search=native={}",
        prefix.join("lib").display()
    );
    println!(
        "cargo:rustc-link-search=native={}",
        rcutils.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=anbai_read_bridge");
    println!("cargo:rustc-link-lib=dylib=rcl_yaml_param_parser");
    println!("cargo:rustc-link-lib=dylib=rcutils");
}
