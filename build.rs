fn main() {
    println!("cargo:rerun-if-changed=assets/openapi.json");
    println!("cargo:rerun-if-changed=static");
    println!("cargo:rerun-if-changed=templates/index.html");
}
