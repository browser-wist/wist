$ErrorActionPreference='Stop'
$p='C:\MYPROJECT\wist\src\ui.html';$s=[IO.File]::ReadAllText($p,[Text.Encoding]::UTF8)
$pos=$s.LastIndexOf('</style>')
$css='.wist-update-toast{left:80px!important;right:auto!important;top:80px!important;width:min(340px,calc(100vw - 112px))!important}'
$s=$s.Insert($pos,$css)
[IO.File]::WriteAllText($p,$s,[Text.UTF8Encoding]::new($false))
