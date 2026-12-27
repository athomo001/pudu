// El icono va dentro del .exe: lo usan la ventana, la barra de tareas y el instalador.
fn main() {
    println!("cargo:rerun-if-changed=../../assets/pudu.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("../../assets/pudu.ico")
        .set("ProductName", "Pudu")
        .set("FileDescription", "Pudu")
        .compile()
        .expect("no se pudo incrustar el icono");
}
