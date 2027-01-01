fn main() {
    // Зашиваем иконку и метаданные в exe (иконка на рабочем столе / в проводнике)
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icon.ico");
        // Постоянная идентичность приложения. Версия сборки может меняться,
        // но имя EXE и метаданные владельца WebView2 должны оставаться Wist.
        res.set("ProductName", "Wist");
        res.set("FileDescription", "Wist browser");
        res.set("InternalName", "wist");
        res.set("OriginalFilename", "wist.exe");
        res.compile().expect("не получилось вшить иконку");
    }
    println!("cargo:rerun-if-changed=icon.ico");
}
