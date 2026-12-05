fn main() {
    println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:lvinux-probe-delayed.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
