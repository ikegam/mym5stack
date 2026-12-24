fn main() {
    println!("cargo:rerun-if-changed=csrc");
    cc::Build::new().file("csrc/sparsexml.c").define("SXML_NO_EXI", None).compile("sparsexml");
}
