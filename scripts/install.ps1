# Install the `shadow` command on Windows from its latest release on GitHub, with nothing to
# compile. In PowerShell:
#
#   irm https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.ps1 | iex
#
# The same as scripts/install.sh: it checks the download against the SHA-256 published beside it,
# puts shadow.exe in %LOCALAPPDATA%\Programs\shadow and adds that folder to your user PATH.
# Builds exist for Windows x86_64 only; elsewhere, build from source:
#   cargo install --locked --git https://github.com/andrewvy/shadowlang shadow-cli
#
# Settings, as environment variables:
#   SHADOW_INSTALL_DIR  where to put shadow.exe
#   SHADOW_RELEASE      a release to install instead of the latest, such as v0.6.0-pre.1
& {
  $ErrorActionPreference = "Stop"
  $ProgressPreference = "SilentlyContinue"
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
  $repo = if ($env:SHADOW_REPO) { $env:SHADOW_REPO } else { "andrewvy/shadowlang" }
  $dir = if ($env:SHADOW_INSTALL_DIR) { $env:SHADOW_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\shadow" }
  function Say($m) { Write-Host "shadow install: $m" }

  $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
  if ($arch -ne "AMD64") {
    throw "there is no prebuilt shadow for Windows on $arch; build it from source with: cargo install --locked --git https://github.com/$repo shadow-cli"
  }
  $asset = "shadow-x86_64-pc-windows-msvc"
  $from = "https://github.com/$repo/releases/latest/download"
  if ($env:SHADOW_RELEASE) { $from = "https://github.com/$repo/releases/download/$env:SHADOW_RELEASE" }

  $tmp = Join-Path ([IO.Path]::GetTempPath()) ("shadow-install-" + [Guid]::NewGuid())
  New-Item -ItemType Directory $tmp | Out-Null
  $sumFile = Join-Path $tmp "sha256"
  $gzFile = Join-Path $tmp "shadow.gz"
  $exeFile = Join-Path $tmp "shadow.exe"
  try {
    try {
      Invoke-WebRequest -UseBasicParsing -Headers @{ "User-Agent" = "shadow-install" } -Uri "$from/$asset.sha256" -OutFile $sumFile
      Invoke-WebRequest -UseBasicParsing -Headers @{ "User-Agent" = "shadow-install" } -Uri "$from/$asset.gz" -OutFile $gzFile
    } catch { throw "couldn't download $from/$asset.gz: $_" }

    $in = [IO.File]::OpenRead($gzFile)
    $out = [IO.File]::Create($exeFile)
    try {
      $gz = New-Object IO.Compression.GZipStream($in, [IO.Compression.CompressionMode]::Decompress)
      $gz.CopyTo($out)
    } finally { $out.Dispose(); $in.Dispose() }
    $want = ((Get-Content $sumFile -Raw).Trim() -split '\s+')[0].ToLower()
    $got = (Get-FileHash -Algorithm SHA256 $exeFile).Hash.ToLower()
    if ($want -ne $got) { throw "$asset does not match its published SHA-256, so it was not installed" }

    $version = & $exeFile version
    if (-not $version) { throw "the build for Windows doesn't run on this machine, so it was not installed" }
    New-Item -ItemType Directory -Force $dir | Out-Null
    $first = -not (Test-Path (Join-Path $dir "shadow.exe"))
    Copy-Item -Force $exeFile (Join-Path $dir "shadow.exe")
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
  Say "installed $version to $(Join-Path $dir 'shadow.exe')"

  $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
  if (-not (($userPath -split ';') -contains $dir)) {
    [Environment]::SetEnvironmentVariable("Path", ((@($userPath, $dir) | Where-Object { $_ }) -join ';'), "User")
    Say "added $dir to your user PATH, for terminals you open from now on"
  }
  if (-not (($env:Path -split ';') -contains $dir)) { $env:Path = "$env:Path;$dir" }
  if ($first) { Write-Host "`nStart a project:`n  mkdir hello; cd hello; shadow init" }
}
