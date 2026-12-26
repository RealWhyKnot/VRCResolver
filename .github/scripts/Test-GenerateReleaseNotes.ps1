#!/usr/bin/env pwsh
#Requires -Version 7.6

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-Git {
    [CmdletBinding()]
    [OutputType([object[]])]

    param([string[]] $Arguments)
    & git @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "git $($Arguments -join ' ') failed with exit code $LASTEXITCODE"
    }
}

function Write-TestFile {
    [CmdletBinding()]
    [OutputType([void])]

    param(
        [string]$Path,
        [string]$Content
    )

    $FullPath = Join-Path (Get-Location) $Path
    $Dir = Split-Path -Parent $FullPath
    if ($Dir -and -not (Test-Path -LiteralPath $Dir)) {
        $null = New-Item -ItemType Directory -Force -Path $Dir
    }
    [System.IO.File]::WriteAllText($FullPath, $Content, $Utf8NoBom)
}

function Save-TestChange {
    [CmdletBinding()]
    [OutputType([void])]

    param(
        [string]$Path,
        [string]$Content,
        [string]$Subject
    )

    Write-TestFile -Path $Path -Content $Content
    Invoke-Git -Arguments @('add', '--', $Path)
    Invoke-Git -Arguments @('commit', '-q', '-m', $Subject)
}

function Assert-IncludedText {
    [CmdletBinding()]
    [OutputType([void])]

    param(
        [string]$Text,
        [string]$Expected
    )

    if (-not $Text.Contains($Expected)) {
        throw "Expected release notes to contain '$Expected'."
    }
}

function Assert-ExcludedText {
    [CmdletBinding()]
    [OutputType([void])]

    param(
        [string]$Text,
        [string]$Unexpected
    )

    if ($Text.Contains($Unexpected)) {
        throw "Expected release notes not to contain '$Unexpected'."
    }
}

$ScriptRoot = Split-Path -Parent $PSCommandPath
$Generator = Join-Path $ScriptRoot 'Generate-ReleaseNotes.ps1'
$TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('vrcresolver.ReleaseNotes.' + [Guid]::NewGuid().ToString('N'))
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$PushedLocation = $false

try {
    $null = New-Item -ItemType Directory -Force -Path $TempRoot
    Push-Location -LiteralPath $TempRoot
    $PushedLocation = $true

    Invoke-Git -Arguments @('init', '-q')
    Invoke-Git -Arguments @('config', 'core.autocrlf', 'false')
    Invoke-Git -Arguments @('config', 'user.name', 'WhyKnot')
    Invoke-Git -Arguments @('config', 'user.email', 'whyknot@example.invalid')

    $null = New-Item -ItemType Directory -Force -Path '.github/release-template'
    foreach ($TemplateName in @('links', 'install', 'uninstall', 'what-you-need-to-do')) {
        Write-TestFile -Path ".github/release-template/$TemplateName.md" -Content ''
    }

    $callOptions1 = @{
        Path    = 'CHANGELOG.md'
        Content = "# Changelog`n`n## Unreleased`n`n_No notable changes since the last release._`n"
        Subject = 'chore: initial changelog'
    }
    Save-TestChange @callOptions1
    Invoke-Git -Arguments @('tag', '-a', 'v2026.5.1.0', '-m', 'vrcresolver 2026.5.1.0')

    $callOptions2 = @{
        Path    = 'src.txt'
        Content = "plain-prerelease`n"
        Subject = 'fix(helper): plain prerelease fallback'
    }
    Save-TestChange @callOptions2
    Invoke-Git -Arguments @('tag', '-a', 'v2026.5.2.0', '-m', 'vrcresolver 2026.5.2.0')

    $callOptions3 = @{
        Path    = 'src.txt'
        Content = "beta`n"
        Subject = 'fix(relay): beta port fallback (2026.5.2.0-beta)'
    }
    Save-TestChange @callOptions3
    Invoke-Git -Arguments @('tag', '-a', 'v2026.5.2.1-beta', '-m', 'vrcresolver 2026.5.2.1-beta')

    $callOptions4 = @{
        Path    = 'src.txt'
        Content = "stable`n"
        Subject = 'fix(vrclog): stable startup tail (2026.5.3.0) (#93)'
    }
    Save-TestChange @callOptions4
    Invoke-Git -Arguments @('tag', '-a', 'v2026.5.3.0', '-m', 'vrcresolver 2026.5.3.0')

    $TemplateDir = Join-Path $TempRoot '.github/release-template'
    $callOptions5 = @{
        Tag            = 'v2026.5.3.0'
        Repo           = 'RealWhyKnot/VRCResolver'
        TemplateDir    = $TemplateDir
        PrereleaseTags = 'v2026.5.2.0'
        SkipScrub      = $true
    }
    $StableNotes = (& $Generator @callOptions5) -join "`n"

    Assert-IncludedText -Text $StableNotes -Expected 'fix(helper): plain prerelease fallback'
    Assert-IncludedText -Text $StableNotes -Expected 'fix(relay): beta port fallback'
    Assert-IncludedText -Text $StableNotes -Expected 'fix(vrclog): stable startup tail'
    Assert-IncludedText -Text $StableNotes -Expected 'compare/v2026.5.1.0...v2026.5.3.0'
    Assert-ExcludedText -Text $StableNotes -Unexpected 'compare/v2026.5.2.0...v2026.5.3.0'
    Assert-ExcludedText -Text $StableNotes -Unexpected 'compare/v2026.5.2.1-beta...v2026.5.3.0'

    $callOptions6 = @{
        Tag            = 'v2026.5.2.1-beta'
        Repo           = 'RealWhyKnot/VRCResolver'
        TemplateDir    = $TemplateDir
        PrereleaseTags = 'v2026.5.2.0'
        SkipScrub      = $true
    }
    $BetaNotes = (& $Generator @callOptions6) -join "`n"

    Assert-IncludedText -Text $BetaNotes -Expected 'fix(relay): beta port fallback'
    Assert-ExcludedText -Text $BetaNotes -Unexpected '(2026.5.2.0-beta)'
    Assert-IncludedText -Text $BetaNotes -Expected 'compare/v2026.5.2.0...v2026.5.2.1-beta'
    Assert-ExcludedText -Text $BetaNotes -Unexpected 'fix(helper): plain prerelease fallback'
    Assert-ExcludedText -Text $BetaNotes -Unexpected 'fix(vrclog): stable startup tail'

    $callOptions7 = @{
        Tag            = 'v2026.5.2.0'
        Repo           = 'RealWhyKnot/VRCResolver'
        TemplateDir    = $TemplateDir
        PrereleaseTags = 'v2026.5.2.0'
        SkipScrub      = $true
    }
    $PlainPrereleaseNotes = (& $Generator @callOptions7) -join "`n"

    Assert-IncludedText -Text $PlainPrereleaseNotes -Expected 'fix(helper): plain prerelease fallback'
    Assert-IncludedText -Text $PlainPrereleaseNotes -Expected 'compare/v2026.5.1.0...v2026.5.2.0'
    Assert-ExcludedText -Text $PlainPrereleaseNotes -Unexpected 'fix(relay): beta port fallback'
    Assert-ExcludedText -Text $StableNotes -Unexpected '(2026.5.3.0)'
    Assert-IncludedText -Text $StableNotes -Expected 'fix(vrclog): stable startup tail (#93)'

    $null = New-Item -ItemType Directory -Force -Path 'artifacts'
    $zipPath = Join-Path $TempRoot 'artifacts/vrcresolver-v2026.5.3.0.zip'
    $manifestPath = Join-Path $TempRoot 'artifacts/vrcresolver-v2026.5.3.0.manifest.tsv'
    $zipSha = 'E8966F33BE8246922756E3E8234CF8309FB6D3151665594203F53BBF5725164B'
    Write-TestFile -Path 'artifacts/vrcresolver-v2026.5.3.0.zip' -Content 'zip'
    $callOptions8 = @{
        Path    = 'artifacts/vrcresolver-v2026.5.3.0.manifest.tsv'
        Content = "A24EA7D3DF2B0718AFF60B5B9EBEBDF590ED4938D81A6B08CDEC7A880B326B0C`t123`tvrcresolver.exe`n"
    }
    Write-TestFile @callOptions8

    $callOptions9 = @{
        Tag            = 'v2026.5.3.0'
        Repo           = 'RealWhyKnot/VRCResolver'
        TemplateDir    = $TemplateDir
        PrereleaseTags = 'v2026.5.2.0'
        ZipPath        = $zipPath
        ZipName        = 'vrcresolver-v2026.5.3.0.zip'
        ZipSize        = 157017922
        ZipSha256      = $zipSha
        Manifest       = $manifestPath
        SkipScrub      = $true
    }
    $IntegrityNotes = (& $Generator @callOptions9) -join "`n"

    Assert-IncludedText -Text $IntegrityNotes -Expected 'vrcresolver-v2026.5.3.0.integrity.tsv'
    Assert-ExcludedText -Text $IntegrityNotes -Unexpected "SHA256: $zipSha"
    Assert-ExcludedText -Text $IntegrityNotes -Unexpected 'vrcresolver.exe                        '

    $SavedFixture = $env:FAKE_GH_RELEASES_FILE
    $FixtureFile = Join-Path $TempRoot 'fake-releases.json'
    function global:gh {
        [CmdletBinding()]
        [OutputType([string])]
        param([Parameter(ValueFromRemainingArguments = $true)][object[]]$CliArgs)

        $arguments = @($CliArgs)
        if ($arguments.Count -ge 2 -and $arguments[0] -eq 'release' -and $arguments[1] -eq 'list') {
            $index = 2
            $fields = $null
            while ($index -lt $arguments.Count) {
                $arg = $arguments[$index]
                if ($arg -is [string] -and $arg -in @('--repo', '--limit', '--json')) {
                    if ($index + 1 -ge $arguments.Count) {
                        $global:LASTEXITCODE = 1
                        return ''
                    }
                    if ($arg -eq '--json') { $fields = $arguments[$index + 1] }
                    $index += 2
                    continue
                }
                $global:LASTEXITCODE = 1
                return ''
            }
            if ($fields -isnot [string] -or $fields -notmatch '^[A-Za-z0-9_]+(,[A-Za-z0-9_]+)*$') {
                $global:LASTEXITCODE = 1
                return ''
            }
            $requested = $fields -split ','
            $rawFixture = [IO.File]::ReadAllText($env:FAKE_GH_RELEASES_FILE)
            $all = $rawFixture | ConvertFrom-Json -AsHashtable
            $projected = foreach ($item in @($all)) {
                $entry = @{}
                foreach ($field in $requested) {
                    if ($item.ContainsKey($field)) { $entry[$field] = $item[$field] }
                }
                $entry
            }
            $global:LASTEXITCODE = 0
            return (ConvertTo-Json -InputObject @($projected) -Depth 4 -Compress)
        }
        if ($arguments.Count -ge 1 -and $arguments[0] -eq 'api') {
            $global:LASTEXITCODE = 0
            return '{"commits":[]}'
        }
        $global:LASTEXITCODE = 1
        return ''
    }

    try {
        $env:FAKE_GH_RELEASES_FILE = $FixtureFile

        $LargeRepo = Join-Path $TempRoot 'large-repo'
        $null = New-Item -ItemType Directory -Force -Path $LargeRepo
        Push-Location -LiteralPath $LargeRepo
        try {
            Invoke-Git -Arguments @('init', '-q')
            Invoke-Git -Arguments @('config', 'core.autocrlf', 'false')
            Invoke-Git -Arguments @('config', 'user.name', 'WhyKnot')
            Invoke-Git -Arguments @('config', 'user.email', 'whyknot@example.invalid')
            $null = New-Item -ItemType Directory -Force -Path '.github/release-template'
            foreach ($TemplateName in @('links', 'install', 'uninstall', 'what-you-need-to-do')) {
                Write-TestFile -Path ".github/release-template/$TemplateName.md" -Content ''
            }
            $baseChangelog = "# Changelog`n`n## Unreleased`n`n### Fixed`n`n- Sentinel fallback bullet (0000000)`n"
            Save-TestChange -Path 'CHANGELOG.md' -Content $baseChangelog -Subject 'chore: base'
            Invoke-Git -Arguments @('tag', '-a', 'v2026.9.5.0', '-m', 'v2026.9.5.0')

            for ($step = 1; $step -le 52; $step++) {
                Invoke-Git -Arguments @('commit', '-q', '--allow-empty', '-m', "feat: large slice commit $step")
            }
            Invoke-Git -Arguments @('tag', '-a', 'v2026.9.30.0', '-m', 'v2026.9.30.0')

            Invoke-Git -Arguments @('commit', '-q', '--allow-empty', '-m', 'fix: beta base commit')
            Invoke-Git -Arguments @('tag', '-a', 'v2026.10.1.0-beta', '-m', 'v2026.10.1.0-beta')
            for ($step = 1; $step -le 51; $step++) {
                Invoke-Git -Arguments @('commit', '-q', '--allow-empty', '-m', "fix: beta slice commit $step")
            }
            Invoke-Git -Arguments @('tag', '-a', 'v2026.10.2.0-beta', '-m', 'v2026.10.2.0-beta')
            Invoke-Git -Arguments @('commit', '-q', '--allow-empty', '-m', 'feat: future stable commit')
            Invoke-Git -Arguments @('tag', '-a', 'v2026.10.17.0', '-m', 'v2026.10.17.0')

            $LargeFixture = @(
                @{
                    tagName      = 'v2026.9.29.0'
                    publishedAt  = '2026-09-29T00:00:00Z'
                    isPrerelease = $false
                    isDraft      = $true
                }
                @{
                    tagName      = 'v2026.10.17.0'
                    publishedAt  = '2026-10-17T00:00:00Z'
                    isPrerelease = $false
                    isDraft      = $false
                }
                @{
                    tagName      = 'v2026.10.2.0-beta'
                    publishedAt  = '2026-10-02T00:00:00Z'
                    isPrerelease = $true
                    isDraft      = $false
                }
                @{
                    tagName      = 'v2026.10.1.0-beta'
                    publishedAt  = '2026-10-01T00:00:00Z'
                    isPrerelease = $true
                    isDraft      = $false
                }
                @{
                    tagName      = 'v2026.9.30.0'
                    publishedAt  = '2026-09-30T00:00:00Z'
                    isPrerelease = $false
                    isDraft      = $false
                }
                @{
                    tagName      = 'v2026.9.5.0'
                    publishedAt  = '2026-09-05T00:00:00Z'
                    isPrerelease = $false
                    isDraft      = $false
                }
            )
            [IO.File]::WriteAllText(
                $FixtureFile,
                (ConvertTo-Json -InputObject $LargeFixture -Depth 4 -Compress),
                $Utf8NoBom
            )

            $LargeTemplateDir = Join-Path $LargeRepo '.github/release-template'
            $largeStableOptions = @{
                Tag         = 'v2026.9.30.0'
                Repo        = 'RealWhyKnot/VRCResolver'
                TemplateDir = $LargeTemplateDir
                SkipScrub   = $true
            }
            $LargeStableNotes = (& $Generator @largeStableOptions) -join "`n"
            Assert-IncludedText -Text $LargeStableNotes -Expected 'feat: large slice commit 1'
            Assert-IncludedText -Text $LargeStableNotes -Expected 'feat: large slice commit 52'
            Assert-IncludedText -Text $LargeStableNotes -Expected 'compare/v2026.9.5.0...v2026.9.30.0'
            Assert-ExcludedText -Text $LargeStableNotes -Unexpected 'Sentinel fallback bullet'
            Assert-ExcludedText -Text $LargeStableNotes -Unexpected 'feat: future stable commit'

            $largeBetaOptions = @{
                Tag         = 'v2026.10.2.0-beta'
                Repo        = 'RealWhyKnot/VRCResolver'
                TemplateDir = $LargeTemplateDir
                SkipScrub   = $true
            }
            $LargeBetaNotes = (& $Generator @largeBetaOptions) -join "`n"
            Assert-IncludedText -Text $LargeBetaNotes -Expected 'fix: beta slice commit 1'
            Assert-IncludedText -Text $LargeBetaNotes -Expected 'fix: beta slice commit 51'
            Assert-IncludedText -Text $LargeBetaNotes -Expected 'compare/v2026.10.1.0-beta...v2026.10.2.0-beta'
            Assert-ExcludedText -Text $LargeBetaNotes -Unexpected 'fix: beta base commit'
            Assert-ExcludedText -Text $LargeBetaNotes -Unexpected 'Sentinel fallback bullet'
        } finally {
            Pop-Location
        }

        $RewrittenRepo = Join-Path $TempRoot 'rewritten-repo'
        $null = New-Item -ItemType Directory -Force -Path $RewrittenRepo
        Push-Location -LiteralPath $RewrittenRepo
        try {
            Invoke-Git -Arguments @('init', '-q')
            Invoke-Git -Arguments @('config', 'core.autocrlf', 'false')
            Invoke-Git -Arguments @('config', 'user.name', 'WhyKnot')
            Invoke-Git -Arguments @('config', 'user.email', 'whyknot@example.invalid')
            $null = New-Item -ItemType Directory -Force -Path '.github/release-template'
            foreach ($TemplateName in @('links', 'install', 'uninstall', 'what-you-need-to-do')) {
                Write-TestFile -Path ".github/release-template/$TemplateName.md" -Content ''
            }
            $baseChangelog = "# Changelog`n`n## Unreleased`n`n### Fixed`n`n- Sentinel fallback bullet (0000000)`n"
            Write-TestFile -Path 'CHANGELOG.md' -Content $baseChangelog
            Invoke-Git -Arguments @('add', '--', 'CHANGELOG.md')
            Save-TestChange -Path 'history.txt' -Content "original`n" -Subject 'chore: stable baseline'
            Invoke-Git -Arguments @('tag', '-a', 'v2026.12.1.0', '-m', 'v2026.12.1.0')
            Save-TestChange -Path 'src.txt' -Content "v1`n" -Subject 'feat: rewritten feature'
            Invoke-Git -Arguments @('tag', '-a', 'v2026.12.2.0-beta', '-m', 'v2026.12.2.0-beta')

            Invoke-Git -Arguments @('checkout', '--orphan', 'rewritten', '-q')
            Invoke-Git -Arguments @('rm', '-rf', '-q', '.')
            $null = New-Item -ItemType Directory -Force -Path '.github/release-template'
            foreach ($TemplateName in @('links', 'install', 'uninstall', 'what-you-need-to-do')) {
                Write-TestFile -Path ".github/release-template/$TemplateName.md" -Content ''
            }
            Write-TestFile -Path 'CHANGELOG.md' -Content $baseChangelog
            Invoke-Git -Arguments @('add', '--', 'CHANGELOG.md')
            Save-TestChange -Path 'history.txt' -Content "rewritten`n" -Subject 'chore: stable baseline'
            $headOut = Invoke-Git -Arguments @('rev-parse', 'HEAD')
            $RewrittenBaseSha = ($headOut | Select-Object -First 1).Trim().Substring(0, 12)
            $oldBaseOut = Invoke-Git -Arguments @('rev-list', '-n', '1', 'v2026.12.1.0')
            if (($oldBaseOut | Select-Object -First 1).Trim().StartsWith($RewrittenBaseSha)) {
                throw 'Expected rewritten baseline commit SHA to differ from orphan tag.'
            }
            Save-TestChange -Path 'src.txt' -Content "v1`n" -Subject 'feat: rewritten feature'
            Invoke-Git -Arguments @('tag', '-a', 'v2026.12.3.0-beta', '-m', 'v2026.12.3.0-beta')
            Save-TestChange -Path 'src.txt' -Content "v2`n" -Subject 'fix: post rewrite fix'
            Invoke-Git -Arguments @('tag', '-a', 'v2026.12.4.0', '-m', 'v2026.12.4.0')

            $RewrittenFixture = @(
                @{ tagName = 'v2026.12.4.0'; publishedAt = '2026-12-04T00:00:00Z'; isPrerelease = $false }
                @{ tagName = 'v2026.12.3.0-beta'; publishedAt = '2026-12-03T00:00:00Z'; isPrerelease = $true }
                @{ tagName = 'v2026.12.2.0-beta'; publishedAt = '2026-12-02T00:00:00Z'; isPrerelease = $true }
                @{ tagName = 'v2026.12.1.0'; publishedAt = '2026-12-01T00:00:00Z'; isPrerelease = $false }
            )
            [IO.File]::WriteAllText(
                $FixtureFile,
                (ConvertTo-Json -InputObject $RewrittenFixture -Depth 4 -Compress),
                $Utf8NoBom
            )

            $RewrittenTemplateDir = Join-Path $RewrittenRepo '.github/release-template'
            $rewrittenStableOptions = @{
                Tag         = 'v2026.12.4.0'
                Repo        = 'RealWhyKnot/VRCResolver'
                TemplateDir = $RewrittenTemplateDir
                SkipScrub   = $true
            }
            $RewrittenStableNotes = (& $Generator @rewrittenStableOptions) -join "`n"
            Assert-IncludedText -Text $RewrittenStableNotes -Expected 'feat: rewritten feature'
            Assert-IncludedText -Text $RewrittenStableNotes -Expected 'fix: post rewrite fix'
            Assert-IncludedText -Text $RewrittenStableNotes -Expected "compare/$RewrittenBaseSha...v2026.12.4.0"
            Assert-ExcludedText -Text $RewrittenStableNotes -Unexpected 'Sentinel fallback bullet'

            $rewrittenBetaOptions = @{
                Tag         = 'v2026.12.3.0-beta'
                Repo        = 'RealWhyKnot/VRCResolver'
                TemplateDir = $RewrittenTemplateDir
                SkipScrub   = $true
            }
            $RewrittenDuplicateBeta = (& $Generator @rewrittenBetaOptions) -join "`n"
            Assert-IncludedText -Text $RewrittenDuplicateBeta -Expected 'feat: rewritten feature'
            Assert-IncludedText -Text $RewrittenDuplicateBeta -Expected "compare/$RewrittenBaseSha...v2026.12.3.0-beta"
            Assert-ExcludedText -Text $RewrittenDuplicateBeta -Unexpected 'Sentinel fallback bullet'
        } finally {
            Pop-Location
        }
    } finally {
        Remove-Item -Path 'function:global:gh' -ErrorAction SilentlyContinue
        $env:FAKE_GH_RELEASES_FILE = $SavedFixture
    }

    Write-Host 'Generate-ReleaseNotes tests passed.'
} finally {
    if ($PushedLocation) {
        Pop-Location
    }
    if (Test-Path -LiteralPath $TempRoot) {
        Remove-Item -LiteralPath $TempRoot -Recurse -Force
    }
}

exit 0
