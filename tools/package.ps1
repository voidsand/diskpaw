[CmdletBinding()]
param([string]$OutputDirectory = "$PSScriptRoot\..\dist")

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..").Path
Push-Location $root
try {
    if ((rustc -vV) -notcontains 'host: x86_64-pc-windows-msvc') {
        throw 'Use the Windows x64 MSVC Rust toolchain.'
    }
    $version = (Get-Content src-tauri/tauri.conf.json -Raw | ConvertFrom-Json).version
    if ($version -notmatch '^\d+\.\d+\.\d+$' -or (Get-Content package.json -Raw | ConvertFrom-Json).version -ne $version) {
        throw 'Review release version.'
    }
    $cargo = Get-Content src-tauri/Cargo.toml -Raw
    if ($cargo -notmatch '(?m)^version = "([^"]+)"' -or $Matches[1] -ne $version) {
        throw 'Cargo version differs from the release version.'
    }
    npm.cmd run build
    if ($LASTEXITCODE) { throw 'Release build failed.' }
    $target = Join-Path $root 'src-tauri\target'
    $exe = Get-Item "$target\release\DiskPaw.exe"
    if ($exe.VersionInfo.ProductVersion -ne $version) { throw 'Unexpected EXE version.' }
    $stage = New-Item -ItemType Directory -Path "$target\portable" -Force
    node tools/notices.mjs "$stage\LICENSE"
    if ($LASTEXITCODE) { throw 'Notice generation failed.' }
    Copy-Item -LiteralPath $exe.FullName -Destination "$stage\DiskPaw.exe"
    @"
DiskPaw v$version - File search and disk space analysis for Windows x64
Tested on Windows 11. Windows 10 is untested. This EXE is unsigned.
Extract the ZIP to a writable folder. WebView2 Runtime is required.
Run DiskPaw.exe. Ready fixed drives are indexed automatically.
Change startup choices in Indexes in the sidebar. Keep data/ when upgrading.
Search ext:mp4, choose By folder, then click a folder to see all indexed items in it.
Size on disk is the default. Choose File size to match the demo.
Moving a folder to the Recycle Bin includes files outside the search.
"@ | Set-Content "$stage\README.txt" -Encoding ascii
    $out = New-Item -ItemType Directory -Path $OutputDirectory -Force
    $name = "DiskPaw-v$version-windows-x64.zip"
    $zip = Join-Path $out.FullName $name
    Compress-Archive -LiteralPath "$stage\DiskPaw.exe","$stage\LICENSE","$stage\README.txt" -DestinationPath $zip -Force
    # Verify the archive itself, including all notices, before writing the checksum.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $names = @('LICENSE', 'README.txt', 'DiskPaw.exe')
        if ($archive.Entries.Count -ne $names.Count) { throw 'Unexpected ZIP entries.' }
        foreach ($entryName in $names) {
            $entry = $archive.GetEntry($entryName)
            if (!$entry) { throw "Missing ZIP entry $entryName." }
            $stream = $entry.Open()
            try {
                $actual = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
                $expected = (Get-FileHash -LiteralPath "$stage\$entryName" -Algorithm SHA256).Hash
                if ($actual -ne $expected) { throw "ZIP content mismatch for $entryName." }
            } finally {
                $stream.Dispose()
            }
        }
    } finally {
        $archive.Dispose()
    }
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $name" | Set-Content "$zip.sha256" -Encoding ascii
    Write-Output "$hash  $zip"
} finally {
    Pop-Location
}
