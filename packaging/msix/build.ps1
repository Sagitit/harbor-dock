[CmdletBinding()]
param(
    [Parameter(Mandatory)] [ValidatePattern('^[A-Za-z0-9.-]{3,50}$')] [string] $IdentityName,
    [Parameter(Mandatory)] [string] $Publisher,
    [Parameter(Mandatory)] [string] $PublisherDisplayName,
    [Parameter(Mandatory)] [string] $MakeAppx,
    [ValidateNotNullOrEmpty()] [string] $AppDisplayName = 'Not Another Dock'
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$makeAppxPath = (Get-Command $MakeAppx -CommandType Application).Source
$output = Join-Path $repo 'target/msix'
$build = Join-Path $output 'cargo'
$stage = Join-Path $output ('package-' + [guid]::NewGuid().ToString('N'))

Push-Location $repo
try {
    $metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE) { throw 'Cargo could not read the package metadata.' }
    $app = $metadata.packages | Where-Object name -eq 'not-another-dock'
    if ($app.version -notmatch '^\d+\.\d+\.\d+$') { throw 'A Store package needs a stable Cargo version.' }
    $version = $app.version + '.0'

    cargo build --locked --release --features store --target-dir $build
    if ($LASTEXITCODE) { throw 'The Store build failed.' }

    $binary = Join-Path $build 'release/not-another-dock.exe'
    $pe = [System.IO.BinaryReader]::new([System.IO.File]::OpenRead($binary))
    try {
        $pe.BaseStream.Position = 0x3c
        $pe.BaseStream.Position = $pe.ReadUInt32()
        if ($pe.ReadUInt32() -ne 0x4550 -or $pe.ReadUInt16() -ne 0x8664) {
            throw 'The Store build must be a Windows x64 executable.'
        }
    } finally {
        $pe.Dispose()
    }

    $artwork = Join-Path $stage 'Assets'
    New-Item -ItemType Directory -Path $artwork -Force | Out-Null
    Copy-Item -LiteralPath $binary -Destination (Join-Path $stage 'NotAnotherDock.exe')
    foreach ($file in @('LICENSE', 'NOTICE')) {
        Copy-Item -LiteralPath (Join-Path $repo $file) -Destination $stage
    }

    Add-Type -AssemblyName System.Drawing
    $icon = [System.Drawing.Image]::FromFile((Join-Path $repo 'assets/icon-256.png'))
    try {
        foreach ($entry in @(
            @{ Name = 'StoreLogo.png'; Size = 50 },
            @{ Name = 'Square44x44Logo.png'; Size = 44 },
            @{ Name = 'Square150x150Logo.png'; Size = 150 }
        )) {
            $bitmap = [System.Drawing.Bitmap]::new($entry.Size, $entry.Size)
            try {
                $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
                try {
                    $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                    $graphics.DrawImage($icon, 0, 0, $entry.Size, $entry.Size)
                } finally {
                    $graphics.Dispose()
                }
                $bitmap.Save((Join-Path $artwork $entry.Name), [System.Drawing.Imaging.ImageFormat]::Png)
            } finally {
                $bitmap.Dispose()
            }
        }
    } finally {
        $icon.Dispose()
    }

    $safeName = [System.Security.SecurityElement]::Escape($IdentityName)
    $safePublisher = [System.Security.SecurityElement]::Escape($Publisher)
    $safePublisherDisplayName = [System.Security.SecurityElement]::Escape($PublisherDisplayName)
    $safeAppDisplayName = [System.Security.SecurityElement]::Escape($AppDisplayName)
    $manifest = @"
<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
         xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
         xmlns:desktop="http://schemas.microsoft.com/appx/manifest/desktop/windows10"
         xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
         IgnorableNamespaces="uap uap10 desktop rescap">
  <Identity Name="$safeName" Publisher="$safePublisher" Version="$version" ProcessorArchitecture="x64" />
  <Properties>
    <DisplayName>$safeAppDisplayName</DisplayName>
    <PublisherDisplayName>$safePublisherDisplayName</PublisherDisplayName>
    <Description>A customizable desktop dock for Windows 11.</Description>
    <Logo>Assets\StoreLogo.png</Logo>
  </Properties>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.22000.0" MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Resources>
    <Resource Language="en-us" />
  </Resources>
  <Applications>
    <Application Id="HarborDock" Executable="NotAnotherDock.exe" uap10:RuntimeBehavior="packagedClassicApp" uap10:TrustLevel="mediumIL">
      <uap:VisualElements DisplayName="$safeAppDisplayName" Description="A customizable desktop dock for Windows 11."
                          Square150x150Logo="Assets\Square150x150Logo.png" Square44x44Logo="Assets\Square44x44Logo.png"
                          BackgroundColor="transparent" />
      <Extensions>
        <desktop:Extension Category="windows.startupTask" Executable="NotAnotherDock.exe" EntryPoint="Windows.FullTrustApplication">
          <desktop:StartupTask TaskId="HarborDockStartup" Enabled="false" DisplayName="$safeAppDisplayName" />
        </desktop:Extension>
      </Extensions>
    </Application>
  </Applications>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
  </Capabilities>
</Package>
"@
    [System.IO.File]::WriteAllText((Join-Path $stage 'AppxManifest.xml'), $manifest)
    $package = Join-Path $output "$IdentityName-$version-x64.msix"
    & $makeAppxPath pack /d $stage /p $package /o
    if ($LASTEXITCODE) { throw 'MakeAppx could not validate and pack the MSIX.' }
    Write-Output $package
} finally {
    Pop-Location
}
