# Arma el MSI a partir de target\release\pudu.exe. Requiere WiX 3 (variable de entorno WIX o -WixBin).
param([string]$WixBin = "$env:WIX\bin")
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$version = (Select-String -Path crates\pudu\Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
New-Item -ItemType Directory -Force dist | Out-Null
& "$WixBin\candle.exe" -nologo -arch x64 "-dVersion=$version" "-dExePath=target\release\pudu.exe" -out dist\pudu.wixobj installer\pudu.wxs
if ($LASTEXITCODE) { exit $LASTEXITCODE }
& "$WixBin\light.exe" -nologo -ext WixUIExtension -cultures:es-es -out "dist\pudu-$version-x64.msi" dist\pudu.wixobj
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Copy-Item target\release\pudu.exe "dist\pudu-$version-x64.exe" -Force
Remove-Item dist\pudu.wixobj, "dist\pudu-$version-x64.wixpdb" -ErrorAction SilentlyContinue
