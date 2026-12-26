#Requires -Version 7.6
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-PublishedRelease {
    [CmdletBinding()]
    [OutputType([object[]])]
    param([string]$Repo)

    if (-not $Repo) { return @() }
    $listJson = & gh release list --repo $Repo --limit 100 --json 'tagName,publishedAt,isPrerelease,isDraft' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $listJson) { return @() }
    try {
        $parsed = $listJson | ConvertFrom-Json -AsHashtable
        $items = [Collections.Generic.List[hashtable]]::new()
        foreach ($release in @($parsed)) {
            if ($release -is [Collections.IDictionary]) {
                if ($release.ContainsKey('isDraft') -and [bool]$release['isDraft']) { continue }
                $items.Add($release)
            }
        }
        return $items.ToArray()
    } catch [System.ArgumentException] {
        Write-Host "::warning::Failed to parse 'gh release list' output: $_."
        return @()
    }
}

function Get-KnownPrereleaseTag {
    [CmdletBinding()]
    [OutputType([hashtable])]
    param([object[]]$PublishedReleases, [string[]]$AdditionalTags)

    $set = @{}
    foreach ($tagName in @($AdditionalTags)) {
        if ($tagName) { $set[$tagName] = $true }
    }
    foreach ($release in @($PublishedReleases)) {
        if ($release -is [Collections.IDictionary] -and $release.ContainsKey('isPrerelease') -and
            $release['isPrerelease'] -and $release.ContainsKey('tagName') -and $release['tagName']) {
            $set[$release['tagName']] = $true
        }
    }
    return $set
}

function Test-IsPrereleaseTag {
    [CmdletBinding()]
    [OutputType([bool])]
    param([string]$Tag, [hashtable]$KnownPrereleaseTags)

    if ($KnownPrereleaseTags -and $KnownPrereleaseTags.ContainsKey($Tag)) { return $true }
    return $Tag -match '^v?\d{4}\.\d+\.\d+\.\d+-.+'
}

function Get-SubjectShaMap {
    [CmdletBinding()]
    [OutputType([hashtable])]
    param([string]$Tag)

    $map = @{}
    $logLines = & git log $Tag --format='%H%x09%s' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $logLines) { return $map }
    foreach ($line in @($logLines)) {
        if (-not $line) { continue }
        $parts = $line -split "`t", 2
        if ($parts.Count -eq 2 -and -not $map.ContainsKey($parts[1])) {
            $map[$parts[1]] = $parts[0]
        }
    }
    return $map
}

function Resolve-PrevTagForSlice {
    [CmdletBinding()]
    [OutputType([hashtable])]
    param([string]$Tag, [string]$Repo, [string[]]$AdditionalPrereleaseTags)

    $ErrorActionPreference = 'Continue'

    $publishedReleases = @(Get-PublishedRelease -Repo $Repo)
    $knownTagArgs = @{
        PublishedReleases = $publishedReleases
        AdditionalTags    = $AdditionalPrereleaseTags
    }
    $knownPrereleaseTags = Get-KnownPrereleaseTag @knownTagArgs
    $isPrerelease = Test-IsPrereleaseTag -Tag $Tag -KnownPrereleaseTags $knownPrereleaseTags

    $describeArgs = [Collections.Generic.List[string]]::new()
    $describeArgs.AddRange([string[]]@('describe', '--tags', '--abbrev=0'))
    if (-not $isPrerelease) {
        $describeArgs.AddRange([string[]]@('--exclude', '*-*'))
        foreach ($preTag in $knownPrereleaseTags.Keys) {
            if ($preTag -and $preTag -ne $Tag) {
                $describeArgs.AddRange([string[]]@('--exclude', $preTag))
            }
        }
    }
    $describeArgs.Add("$Tag^")
    $prevRef = & git @describeArgs 2>$null
    if ($LASTEXITCODE -eq 0 -and $prevRef) {
        $prevTag = $prevRef.Trim()
        $count = & git rev-list --count "$prevTag..$Tag" 2>$null
        if ($LASTEXITCODE -eq 0 -and [int]$count -le 50) {
            return @{
                Tag        = $prevTag
                CompareRef = $prevTag
                LogArgs    = @("$prevTag..$Tag")
                Display    = "$prevTag..$Tag"
                Source     = 'describe'
            }
        }
        Write-Host (
            "::warning::Slice from $prevTag..$Tag is $count commits (>50 cap). Falling back to " +
            'subject-match against the most recent published release.'
        )
    }

    if ($Repo) {
        if ($publishedReleases.Count -eq 0) {
            Write-Host (
                "::warning::'gh release list' produced no usable output (gh not authed or no releases " +
                'yet). Falling back to first-release changelog notes.'
            )
        } else {
            $tagPublishedAt = $null
            foreach ($release in $publishedReleases) {
                if ($release.ContainsKey('tagName') -and $release['tagName'] -eq $Tag -and
                    $release.ContainsKey('publishedAt') -and $release['publishedAt']) {
                    $tagPublishedAt = [string]$release['publishedAt']
                    break
                }
            }

            $tagShaRaw = & git rev-list -n 1 $Tag 2>$null
            $tagSha = if ($LASTEXITCODE -eq 0 -and $tagShaRaw) { $tagShaRaw.Trim() } else { $null }

            $candidates = [Collections.Generic.List[hashtable]]::new()
            foreach ($release in $publishedReleases) {
                if (-not $release.ContainsKey('tagName') -or -not $release['tagName']) { continue }
                if ($release['tagName'] -eq $Tag) { continue }
                $releaseIsPre = $release.ContainsKey('isPrerelease') -and [bool]$release['isPrerelease']
                if (-not $isPrerelease -and $releaseIsPre) { continue }
                if ($tagPublishedAt -and $release.ContainsKey('publishedAt') -and $release['publishedAt']) {
                    if (([string]$release['publishedAt']) -ge $tagPublishedAt) { continue }
                }
                $candidates.Add($release)
            }

            $orderedCandidates = @($candidates | Sort-Object { $_['publishedAt'] } -Descending)
            $subjectShaMap = $null
            foreach ($candidate in $orderedCandidates) {
                $candidatePrevTag = [string]$candidate['tagName']
                $orphanShaRaw = & git rev-list -n 1 $candidatePrevTag 2>$null
                if ($LASTEXITCODE -ne 0 -or -not $orphanShaRaw) { continue }
                $orphanSha = $orphanShaRaw.Trim()
                if ($tagSha -and $orphanSha -eq $tagSha) { continue }

                & git merge-base --is-ancestor $orphanSha $Tag 2>$null
                if ($LASTEXITCODE -eq 0) {
                    Write-Host (
                        "::warning::Using published release $candidatePrevTag as slice base " +
                        'after describe exceeded the sanity cap.'
                    )
                    return @{
                        Tag        = $candidatePrevTag
                        CompareRef = $candidatePrevTag
                        LogArgs    = @("$candidatePrevTag..$Tag")
                        Display    = "$candidatePrevTag..$Tag"
                        Source     = 'published-release'
                    }
                }

                $orphanSubject = & git show -s --format=%s $orphanSha 2>$null
                if ($LASTEXITCODE -ne 0 -or -not $orphanSubject) { continue }
                if ($null -eq $subjectShaMap) {
                    $subjectShaMap = Get-SubjectShaMap -Tag $Tag
                }
                if ($subjectShaMap.ContainsKey($orphanSubject)) {
                    $rebasedSha = [string]$subjectShaMap[$orphanSubject]
                    if ($tagSha -and $rebasedSha -eq $tagSha) { continue }
                    $shortSha = $rebasedSha.Substring(0, 12)
                    Write-Host (
                        "::warning::Subject-matched slice: prev tag $candidatePrevTag (orphan sha " +
                        "$($orphanSha.Substring(0, 12))) matches current-history sha $shortSha by " +
                        "subject; using $shortSha..$Tag."
                    )
                    return @{
                        Tag        = $candidatePrevTag
                        CompareRef = $shortSha
                        LogArgs    = @("$rebasedSha..$Tag")
                        Display    = "$candidatePrevTag..$Tag (subject-matched at $shortSha)"
                        Source     = 'subject-match'
                    }
                }
                Write-Host (
                    "::warning::Prev tag $candidatePrevTag subject '$orphanSubject' not found in " +
                    "current $Tag history."
                )
            }
        }
    }

    Write-Host "::warning::No prior tag or published release matched; treating $Tag as the first release."
    return @{
        Tag        = $null
        CompareRef = $null
        LogArgs    = @()
        Display    = "$Tag (first release)"
        Source     = 'first-release'
    }
}

Export-ModuleMember -Function Resolve-PrevTagForSlice
