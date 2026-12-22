# Install the `shadow` command on Windows from the binaries CI publishes on GitHub, with nothing
# to compile. In PowerShell:
#
#   irm https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.ps1 | iex
#
# The same as scripts/install.sh: it picks the build of main's current rust/ folder (the newest
# build, if main's is still being made), checks the download against the SHA-256 published beside
# it, puts shadow.exe in %LOCALAPPDATA%\Programs\shadow and adds that folder to your user PATH.
# Builds exist for Windows x86_64 only; elsewhere, build from source:
#   cargo install --locked --git https://github.com/andrewvy/shadowlang shadow-cli
#
# Settings, as environment variables:
#   SHADOW_INSTALL_DIR  where to put shadow.exe
#   SHADOW_RELEASE      a release tag to install, such as shadow-f78bc7526bfd27b2
#   GITHUB_TOKEN        sent to the GitHub API if set, for its higher rate limit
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
  $headers = @{ "User-Agent" = "shadow-install" }
  if ($env:GITHUB_TOKEN) { $headers["Authorization"] = "Bearer $env:GITHUB_TOKEN" }
  function Api($path) { Invoke-RestMethod -Headers $headers -Uri "https://api.github.com/repos/$repo/$path" }

  # Releases are named shadow-<first 16 hex digits of the git tree hash of rust/>.
  $tags = @()
  if ($env:SHADOW_RELEASE) {
    $tags = @($env:SHADOW_RELEASE)
  } else {
    try {
      $rust = (Api "git/trees/main").tree | Where-Object { $_.path -eq "rust" } | Select-Object -First 1
      if ($rust) { $tags += "shadow-" + $rust.sha.Substring(0, 16) }
    } catch {}
    try {
      # Invoke-RestMethod hands back a JSON array as one object; take it apart first.
      $releases = foreach ($r in (Api "releases?per_page=30")) { $r }
      $tags += $releases | Where-Object { $_.tag_name -like "shadow-*" } |
        Sort-Object { [DateTime]$_.created_at } -Descending | Select-Object -First 5 | ForEach-Object { $_.tag_name }
    } catch {}
    $tags = @($tags | Select-Object -Unique)
    if ($tags.Count -eq 0) { throw "couldn't list the releases of $repo (GitHub's API rate limit? set GITHUB_TOKEN)" }
  }

  $tmp = Join-Path ([IO.Path]::GetTempPath()) ("shadow-install-" + [Guid]::NewGuid())
  New-Item -ItemType Directory $tmp | Out-Null
  $sumFile = Join-Path $tmp "sha256"
  $gzFile = Join-Path $tmp "shadow.gz"
  $exeFile = Join-Path $tmp "shadow.exe"
  try {
    $found = $null
    foreach ($tag in $tags) {
      $base = "https://github.com/$repo/releases/download/$tag/$asset"
      try {
        Invoke-WebRequest -UseBasicParsing -Headers @{ "User-Agent" = "shadow-install" } -Uri "$base.sha256" -OutFile $sumFile
        Invoke-WebRequest -UseBasicParsing -Headers @{ "User-Agent" = "shadow-install" } -Uri "$base.gz" -OutFile $gzFile
        $found = $tag; break
      } catch {}
    }
    if (-not $found) { throw "no release has $asset yet (tried: $($tags -join ', '))" }

    $in = [IO.File]::OpenRead($gzFile)
    $out = [IO.File]::Create($exeFile)
    try {
      $gz = New-Object IO.Compression.GZipStream($in, [IO.Compression.CompressionMode]::Decompress)
      $gz.CopyTo($out)
    } finally { $out.Dispose(); $in.Dispose() }
    $want = ((Get-Content $sumFile -Raw).Trim() -split '\s+')[0].ToLower()
    $got = (Get-FileHash -Algorithm SHA256 $exeFile).Hash.ToLower()
    if ($want -ne $got) { throw "$found/$asset does not match its published SHA-256, so it was not installed" }

    $version = & $exeFile version
    if (-not $version) { throw "the build for Windows doesn't run on this machine, so it was not installed" }
    New-Item -ItemType Directory -Force $dir | Out-Null
    $first = -not (Test-Path (Join-Path $dir "shadow.exe"))
    Copy-Item -Force $exeFile (Join-Path $dir "shadow.exe")
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
  Say "installed $version ($found) to $(Join-Path $dir 'shadow.exe')"

  $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
  if (-not (($userPath -split ';') -contains $dir)) {
    [Environment]::SetEnvironmentVariable("Path", ((@($userPath, $dir) | Where-Object { $_ }) -join ';'), "User")
    Say "added $dir to your user PATH, for terminals you open from now on"
  }
  if (-not (($env:Path -split ';') -contains $dir)) { $env:Path = "$env:Path;$dir" }
  if ($first) { Write-Host "`nStart a project:`n  mkdir hello; cd hello; shadow init" }
}
