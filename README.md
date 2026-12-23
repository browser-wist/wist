# Wist Browser

**Wist** — компактный браузер для Windows на базе [Wry](https://github.com/tauri-apps/wry), [TAO](https://github.com/tauri-apps/tao) и Microsoft Edge WebView2.

[![Release](https://img.shields.io/github/v/release/WIST-Browser/wist?label=release)](https://github.com/WIST-Browser/wist/releases)
[![License](https://img.shields.io/badge/license-see%20repository-lightgrey)](LICENSE)

## Возможности

- Вкладки и управление ими, включая восстановление недавно закрытых вкладок.
- Адресная строка и поиск в интернете.
- Закладки, история посещений и список загрузок.
- Менеджер паролей с локальным защищённым хранилищем.
- Тёмная и светлая темы, настройка акцентного цвета и оформления интерфейса.
- Настраиваемое расположение вкладок и панели закладок.
- Собственные фоны стартовой страницы, в том числе изображения и короткие видео.
- Мини-плееры Spotify и Яндекс Музыки.
- Режим экономии памяти с выгрузкой неактивных вкладок.
- Проверка новых версий через GitHub Releases.

> Wist использует системный движок Microsoft Edge WebView2. Это не отдельная сборка Chromium.

## Скачать и установить

Откройте страницу **[Wist Releases](https://github.com/WIST-Browser/wist/releases)** и скачайте файл `Wist-Setup-1.1.0.exe` из последнего релиза.

1. Запустите установщик.
2. Подтвердите запрос Windows на права администратора.
3. Следуйте инструкциям установщика.
4. При необходимости установщик установит Microsoft Edge WebView2 Runtime.
5. Запустите Wist через ярлык в меню «Пуск» или на рабочем столе.

**Системные требования:** Windows 10/11 x64 и Microsoft Edge WebView2 Runtime. Установщик содержит автономный bootstrapper WebView2 и проверяет наличие Runtime перед установкой.

## Сборка из исходников

### Требования

- Windows 10/11 x64.
- Rust toolchain с целью `x86_64-pc-windows-msvc`.
- Visual Studio Build Tools с компонентами C++ для MSVC и Windows SDK.
- Inno Setup 6 — для создания установщика.
- .NET Framework 4.x Compiler (`csc.exe`) — для сборки небольшого launcher установщика.

### Сборка браузера

Из корня репозитория:

```powershell
cargo build --release
```

Исполняемый файл появится в:

```
target\release\wist.exe
```

### Сборка установщика

В текущей конфигурации Inno Setup ожидает release-файл по пути `C:\wist_build\release\wist.exe`. После успешной сборки скопируйте туда бинарник либо скорректируйте путь в `installer\Wist.iss`.

Затем откройте `installer\Wist.iss` в Inno Setup Compiler или выполните:

```powershell
& "$env:LOCALAPPDATA\Programs\Inno\ISCC.exe" ".\installer\Wist.iss"
```

Выходной файл Inno Setup появится в каталоге `dist\`. Для итогового установщика с повышением прав используется launcher из `installer\WistLauncher.cs` и манифест `installer\WistLauncher.manifest`.

## Структура проекта

- `src/main.rs` — окно браузера, вкладки, IPC и системная логика.
- `src/ui.html` — интерфейс браузера.
- `src/start.html` — стартовая страница.
- `src/settings.html` — настройки.
- `src/vault.rs` — защищённое хранилище паролей.
- `installer/` — сценарий Inno Setup и файлы launcher.
- `site/index.html` — исходник сайта проекта.
- `build.rs` — встраивание иконки и метаданных Windows.

## Обновления

Wist проверяет наличие новой версии через GitHub Releases этого репозитория. Установщик и заметки к выпуску публикуются на странице [Releases](https://github.com/WIST-Browser/wist/releases).

## Обратная связь

Сообщайте об ошибках и предлагайте улучшения через [GitHub Issues](https://github.com/WIST-Browser/wist/issues).

---

© WIST-Browser
