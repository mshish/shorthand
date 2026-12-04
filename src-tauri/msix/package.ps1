<#
.SYNOPSIS
  Packages a published Shorthand release as MSIX for the Microsoft Store.

.DESCRIPTION
  Tauri's bundler makes MSI and NSIS installers but not MSIX, so this follows
  Microsoft's manual packaging path: lay out the app's files, add an
  AppxManifest.xml, and pack the folder with MakeAppx from the Windows SDK.

  The files come from the release's own MSIs (an administrative install,
  msiexec /a, which extracts without installing), so the MSIX carries exactly
  the binaries the release shipped. The tile and Store logos are the
  Square*Logo / StoreLogo images `tauri icon` already generates into
  src-tauri/icons from the app icon.

  Output, in -OutDir: Shorthand_<version>_<arch>.msix per architecture, and
  Shorthand_<version>.msixbundle holding all of them. Packages are unsigned;
  the Store signs MSIX after certification. To install one locally, see
  src-tauri/msix/README.md.

.PARAMETER Tag
  Release tag, e.g. shorthand-v0.12.0. Empty means the latest release.

.PARAMETER Version
  Four-part package version. Empty means derived from the tag (see below).
#>
param(
  [string]$Tag = "",
  [string]$Version = "",
  [string]$OutDir = "dist",
  [string[]]$Arch = @("x64", "arm64")
)

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$icons = Join-Path $here "..\icons"

$identityName = if ($env:MSIX_IDENTITY_NAME) { $env:MSIX_IDENTITY_NAME } else { "HorizonVector.Shorthand.Placeholder" }
$publisher = if ($env:MSIX_PUBLISHER) { $env:MSIX_PUBLISHER } else { "CN=ShorthandPlaceholder" }
$displayName = if ($env:MSIX_DISPLAY_NAME) { $env:MSIX_DISPLAY_NAME } else { "Shorthand" }
$publisherDisplayName = if ($env:MSIX_PUBLISHER_DISPLAY_NAME) { $env:MSIX_PUBLISHER_DISPLAY_NAME } else { "Horizon Vector Partners LLC" }

if (-not $Tag) {
  $Tag = gh release view --json tagName -q .tagName
  if ($LASTEXITCODE -ne 0 -or -not $Tag) { throw "Could not read the latest release tag" }
}
if ($Tag -notmatch '^shorthand-v(\d+)\.(\d+)\.(\d+)$') { throw "Tag '$Tag' is not shorthand-vX.Y.Z" }
$semver = "$($Matches[1]).$($Matches[2]).$($Matches[3])"

if (-not $Version) {
  # The Store requires the first part to be non-zero and the fourth to be 0.
  # Shorthand is 0.x, so the major is shifted up by one: 0.12.0 -> 1.12.0.0.
  # Shifting every version (not only 0.x) keeps Store versions increasing
  # when Shorthand reaches 1.0 (1.0.0 -> 2.0.0.0, above 1.12.0.0).
  $Version = "{0}.{1}.{2}.0" -f ([int]$Matches[1] + 1), $Matches[2], $Matches[3]
}
if ($Version -notmatch '^[1-9]\d*\.\d+\.\d+\.0$') { throw "Version '$Version' must be N.N.N.0 with a non-zero first part" }

$sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" |
  Sort-Object FullName -Descending | Select-Object -First 1
if (-not $sdk) { throw "makeappx.exe not found; install the Windows 10/11 SDK" }
$makeappx = $sdk.FullName
Write-Host "Packaging $Tag as $Version with $makeappx"

function Escape-Xml([string]$s) { [System.Security.SecurityElement]::Escape($s) }

$work = Join-Path ([System.IO.Path]::GetTempPath()) "shorthand-msix-$([guid]::NewGuid().ToString('N'))"
$packages = Join-Path $work "packages"
New-Item -ItemType Directory -Force $packages, $OutDir | Out-Null
$template = Get-Content -Raw (Join-Path $here "AppxManifest.xml.in")

foreach ($a in $Arch) {
  $msiName = "Shorthand_${semver}_${a}_en-US.msi"
  $dl = Join-Path $work "dl-$a"
  gh release download $Tag -p $msiName -D $dl
  if ($LASTEXITCODE -ne 0) { throw "Could not download $msiName from $Tag" }

  $admin = Join-Path $work "admin-$a"
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @(
    "/a", "`"$(Join-Path $dl $msiName)`"", "/qn", "TARGETDIR=`"$admin`"", "/L*v", "`"$work\msiexec-$a.log`"")
  if ($p.ExitCode -ne 0) { Get-Content "$work\msiexec-$a.log" -Tail 40; throw "msiexec /a failed for $msiName ($($p.ExitCode))" }

  $exe = Get-ChildItem $admin -Recurse -Filter shorthand.exe | Select-Object -First 1
  if (-not $exe) { throw "shorthand.exe not found in $msiName" }

  $layout = Join-Path $work "layout-$a"
  Copy-Item -Recurse $exe.Directory.FullName $layout
  New-Item -ItemType Directory -Force (Join-Path $layout "Assets") | Out-Null
  foreach ($logo in "Square44x44Logo", "Square71x71Logo", "Square150x150Logo", "StoreLogo") {
    Copy-Item (Join-Path $icons "$logo.png") (Join-Path $layout "Assets\$logo.png")
  }

  $manifest = $template.
    Replace("{{IDENTITY_NAME}}", (Escape-Xml $identityName)).
    Replace("{{PUBLISHER}}", (Escape-Xml $publisher)).
    Replace("{{DISPLAY_NAME}}", (Escape-Xml $displayName)).
    Replace("{{PUBLISHER_DISPLAY_NAME}}", (Escape-Xml $publisherDisplayName)).
    Replace("{{VERSION}}", $Version).
    Replace("{{ARCH}}", $a)
  [System.IO.File]::WriteAllText((Join-Path $layout "AppxManifest.xml"), $manifest, [System.Text.UTF8Encoding]::new($false))

  $msix = Join-Path $packages "Shorthand_${Version}_${a}.msix"
  & $makeappx pack /d $layout /p $msix /o
  if ($LASTEXITCODE -ne 0) { throw "makeappx pack failed for $a" }
  Copy-Item $msix $OutDir
}

$bundle = Join-Path $OutDir "Shorthand_${Version}.msixbundle"
& $makeappx bundle /d $packages /p $bundle /bv $Version /o
if ($LASTEXITCODE -ne 0) { throw "makeappx bundle failed" }

Get-ChildItem $OutDir | ForEach-Object { "{0}  {1:N1} MB" -f $_.Name, ($_.Length / 1MB) }
