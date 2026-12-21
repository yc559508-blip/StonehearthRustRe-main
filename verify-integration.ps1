#Requires -Version 5.1
# 核对本整合目录是否具备运行所需的源码、定义包和原版媒体资源。
$root = $PSScriptRoot
$checks = [ordered]@{
    'Cargo.toml' = 'Cargo.toml'
    '核心定义包 stonehearth.zip' = 'assets\core\definitions\stonehearth.zip'
    '核心定义包 rayyas_children.zip' = 'assets\core\definitions\rayyas_children.zip'
    '核心定义包 northern_alliance.zip' = 'assets\core\definitions\northern_alliance.zip'
    '原版媒体标记 data/rigs' = 'assets\base\data\rigs'
    '原版实体资源 entities' = 'assets\base\entities'
    '原版职业资源 jobs' = 'assets\base\jobs'
    '原版界面资源 ui' = 'assets\base\ui'
    'Rayya 王国资源' = 'assets\base\data\kingdoms\rayyas_children\manifest.json'
    'Northern 王国资源' = 'assets\base\data\kingdoms\northern_alliance\manifest.json'
    '英文词典' = 'assets\base\locales\en.json'
    '中文词典' = 'assets\base\locales\zh-CN.json'
}
$failed = $false
foreach ($entry in $checks.GetEnumerator()) {
    $path = Join-Path $root $entry.Value
    $ok = Test-Path -LiteralPath $path
    '{0,-32} {1}' -f $entry.Key, ($(if ($ok) { 'OK' } else { 'MISSING' }))
    if (-not $ok) { $failed = $true }
}
''
'运行时文件：'
foreach ($file in 'StonehearthRustRe.exe', 'sh_server.exe', 'assets\core\bin\sh_core.dll') {
    $path = Join-Path $root $file
    '{0,-32} {1}' -f $file, ($(if (Test-Path -LiteralPath $path) { 'OK' } else { '未构建' }))
}
if ($failed) { exit 1 }
exit 0
