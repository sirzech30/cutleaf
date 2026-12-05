use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");

    let linked = Command::new("pkg-config")
        .args(["--libs", "poppler-glib", "cairo", "gobject-2.0", "glib-2.0"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());

    if let Some(flags) = linked {
        for flag in flags.split_whitespace() {
            if let Some(dir) = flag.strip_prefix("-L") {
                println!("cargo:rustc-link-search=native={dir}");
            } else if let Some(lib) = flag.strip_prefix("-l") {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
    } else {
        println!("cargo:rustc-link-lib=poppler-glib");
        println!("cargo:rustc-link-lib=cairo");
        println!("cargo:rustc-link-lib=gobject-2.0");
        println!("cargo:rustc-link-lib=glib-2.0");
    }

    slint_build::compile("ui/app.slint").expect("failed to compile ui/app.slint");
}
