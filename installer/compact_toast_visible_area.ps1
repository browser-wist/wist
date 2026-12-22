$p='C:\MYPROJECT\wist\src\ui.html';$s=[IO.File]::ReadAllText($p,[Text.Encoding]::UTF8);$pos=$s.LastIndexOf('</style>')
$css=@'
.wist-update-toast{top:80px!important;left:80px!important;right:auto!important;width:min(520px,calc(100vw - 112px))!important;height:40px!important;min-height:40px;display:flex!important;align-items:center;gap:9px;padding:5px 8px!important;border-radius:9px!important;overflow:hidden}
.wist-update-head{flex:1;min-width:0;gap:7px}.wist-update-head small{display:none!important}.wist-update-head b{font-size:11px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.wist-update-icon{width:26px;height:26px;font-size:15px}.wist-update-x{width:22px;height:22px;font-size:16px}.wist-update-actions{margin:0!important;gap:5px}.wist-update-actions button,.wist-update-actions a{padding:5px 7px!important;font-size:10px!important;white-space:nowrap}
'@
$s=$s.Insert($pos,$css);[IO.File]::WriteAllText($p,$s,[Text.UTF8Encoding]::new($false))