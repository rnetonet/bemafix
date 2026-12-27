/// Embute o ícone. O GPUI usa o recurso de número 1 como ícone da janela.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources");
    embed_resource::compile("resources/bemafix.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embutir o ícone");
}
