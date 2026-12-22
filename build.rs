fn main() {
    // Зашиваем иконку и метаданные в exe (иконка на рабочем столе / в проводнике)
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icon.ico");
        res.set("ProductName", "Wist");
        res.set("FileDescription", "Wist browser");
        res.compile().expect("не получилось вшить иконку");
    }
    println!("cargo:rerun-if-changed=icon.ico");
}
