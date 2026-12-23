# Fetch the released shadow.exe for a commit, instead of compiling it (Windows).
#
#   powershell -File scripts\fetch-shadow.ps1 [-Commit <commit>] [-Quiet]   # prints the path
#
# The same as scripts/fetch-shadow.sh (read it for the details): it takes the release whose binaries
# were built from the same rust/ folder (their labels have its git tree hash). A binary is used only
# if it checks out against its own run on main: uploaded by github-actions[bot], labelled with a
# run of release.yml on main, whose successful "Build x86_64-pc-windows-msvc" job printed this rust/
# tree and the binary's SHA-256 in its log.
# It is kept in $env:SHADOW_BIN_CACHE, else %LOCALAPPDATA%\shadowlang\bin\<key>\shadow.exe.
# Needs git and an authenticated gh. Exits 1 when no release has the commit's rust/.
param([string]$Commit = "HEAD", [switch]$Quiet)
$ErrorActionPreference = "Stop"
$Repo = if ($env:SHADOW_REPO) { $env:SHADOW_REPO } else { "andrewvy/shadowlang" }
function Say($m) { if (-not $Quiet) { [Console]::Error.WriteLine("fetch-shadow: $m") } }
function GhJson($path) {
  $out = & gh api $path 2>$null
  if ($LASTEXITCODE -ne 0) { return $null }
  return ($out | Out-String | ConvertFrom-Json)
}

$root = Split-Path -Parent $PSScriptRoot
$tree = (& git -C $root rev-parse --verify --quiet "${Commit}:rust" 2>$null)
if ($LASTEXITCODE -ne 0 -or -not $tree) { Say "no rust/ folder at $Commit"; exit 1 }
$key = $tree.Substring(0, 16)
$triple = "x86_64-pc-windows-msvc"
$name = "shadow-$triple"
$asset = "$name.gz"
$cache = if ($env:SHADOW_BIN_CACHE) { $env:SHADOW_BIN_CACHE } else { Join-Path $env:LOCALAPPDATA "shadowlang\bin" }
$dest = Join-Path (Join-Path $cache $key) "shadow.exe"
# A cached binary was checked when it was fetched.
if (Test-Path $dest) { Write-Output $dest; exit 0 }
# bin\shadow.cmd (-Quiet) asks at every command: that no release has this rust/ is good for 5 minutes.
$none = Join-Path $cache "$key.none"
if ($Quiet -and (Test-Path $none) -and (Get-Item $none).LastWriteTime -gt (Get-Date).AddMinutes(-5)) { exit 1 }

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { Say "gh is not installed, so the prebuilt binary can't be fetched"; exit 1 }
& gh api "repos/$Repo" --silent 2>$null | Out-Null
if ($LASTEXITCODE -ne 0) { Say "gh can't read ${Repo}: sign in as an account that can (gh auth login, or gh auth switch), or set GH_TOKEN"; exit 1 }
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("shadow-" + [Guid]::NewGuid())
New-Item -ItemType Directory $tmp | Out-Null
try {
  # REST only (gh api): GraphQL, which `gh release download` uses, is blocked in cloud sessions.
  $rel = $null; $a = $null
  for ($page = 1; $page -le 10 -and -not $a; $page++) {
    # (Windows PowerShell hands back a JSON array as one object; take it apart.)
    $list = @(GhJson "repos/$Repo/releases?per_page=100&page=$page" | ForEach-Object { $_ })
    foreach ($r in $list) {
      $a = $r.assets | Where-Object { $_.name -eq $asset -and "$($_.label)".EndsWith(" rust $key") } | Select-Object -First 1
      if ($a) { $rel = $r; break }
    }
    if ($list.Count -lt 100) { break }
  }
  if (-not $a) {
    # Until 0.6.0-pre.1 CI built every push to main, as the release shadow-<key>.
    $rel = GhJson "repos/$Repo/releases/tags/shadow-$key"
    if ($rel) { $a = $rel.assets | Where-Object { $_.name -eq $asset } | Select-Object -First 1 }
  }
  if (-not $a) {
    New-Item -ItemType Directory -Force $cache | Out-Null
    Set-Content $none ""
    Say "no release has rust/ $key for $triple (yet): run the Release action on main to make one"; exit 1
  }
  Remove-Item -Force $none -ErrorAction SilentlyContinue
  $tag = $rel.tag_name
  if ($rel.author.login -ne "github-actions[bot]" -or $a.uploader.login -ne "github-actions[bot]") {
    Say "refusing $tag/${asset}: not uploaded by CI"; exit 1
  }
  if ("$($a.label)" -notmatch '^run (\d+)( rust |$)') { Say "refusing $tag/${asset}: its label names no CI run"; exit 1 }
  $run = $Matches[1]

  # The run must be main's own: the Release action started on main, or (older builds) main's CI.
  $r = GhJson "repos/$Repo/actions/runs/$run"
  if (-not $r) { Say "can't read CI run $run"; exit 1 }
  $ours = ($r.path -eq ".github/workflows/release.yml" -and $r.event -eq "workflow_dispatch") -or
    ($r.path -eq ".github/workflows/ci.yml" -and @("push", "schedule", "workflow_dispatch") -contains $r.event)
  if (-not $ours -or $r.head_branch -ne "main" -or $r.repository.full_name -ne $Repo) {
    Say "refusing $tag/${asset}: run $run is not main's own CI"; exit 1
  }

  # Copy gh's stdout as bytes: a PowerShell 5 pipe or redirect would re-encode it as text.
  $gz = Join-Path $tmp $asset
  $psi = New-Object Diagnostics.ProcessStartInfo (Get-Command gh).Source
  $psi.Arguments = "api -H `"Accept: application/octet-stream`" repos/$Repo/releases/assets/$($a.id)"
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $p = [Diagnostics.Process]::Start($psi)
  $fs = [IO.File]::Create($gz)
  try { $p.StandardOutput.BaseStream.CopyTo($fs) } finally { $fs.Dispose() }
  $p.WaitForExit()
  if ($p.ExitCode -ne 0) { Say "downloading $asset failed"; exit 1 }
  $exe = Join-Path $tmp "shadow.exe"
  $in = [IO.File]::OpenRead($gz)
  $out = [IO.File]::Create($exe)
  try {
    $z = New-Object IO.Compression.GZipStream($in, [IO.Compression.CompressionMode]::Decompress)
    $z.CopyTo($out)
    $z.Dispose()
  } finally { $out.Dispose(); $in.Dispose() }
  $sum = (Get-FileHash -Algorithm SHA256 $exe).Hash.ToLower()

  # ...and its "Build <triple>" job must have printed this tree and this hash in its log.
  $want = " shadow-build tree=$tree file=$name sha256=$sum"
  $jobs = GhJson "repos/$Repo/actions/runs/$run/jobs?filter=all&per_page=100"
  # Build logs hold terminal colour codes, which newer gh refuses to print without this flag.
  $esc = @()
  $ErrorActionPreference = "Continue"
  $help = & gh api --help 2>&1 | Out-String
  $ErrorActionPreference = "Stop"
  if ($help.Contains("--allow-escape-sequences")) { $esc = @("--allow-escape-sequences") }
  $ok = $false
  $logErr = ""
  foreach ($j in ($jobs.jobs | Where-Object { $_.name -eq "Build $triple" -and $_.conclusion -eq "success" })) {
    $log = ""
    # GitHub can take a minute to make a finished job's log readable.
    foreach ($wait in 0, 10, 20, 30) {
      Start-Sleep -Seconds $wait
      $logErr = ""
      # Windows PowerShell turns a native command's stderr into errors, which "Stop" would throw.
      $ErrorActionPreference = "Continue"
      $log = & gh api @esc "repos/$Repo/actions/jobs/$($j.id)/logs" 2>&1 | Out-String
      $code = $LASTEXITCODE
      $ErrorActionPreference = "Stop"
      if ($code -eq 0) { break }
      $logErr = " (reading job $($j.id)'s log failed: $($log.Trim()))"
      $log = ""
    }
    if ($log.Contains($want)) { $ok = $true; break }
  }
  if (-not $ok) { Say "refusing $tag/${asset}: CI run $run's build log does not show rust/ $tree with sha256 $sum$logErr"; exit 1 }

  New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
  Move-Item -Force $exe $dest
  Say "fetched $tag for rust/ $key ($triple, CI run $run) into $dest"
  Write-Output $dest
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
