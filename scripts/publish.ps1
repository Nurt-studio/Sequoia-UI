<#
.SYNOPSIS
Publishes the SequoiaUI crates required by sequoia-ui to crates.io.

.DESCRIPTION
Builds the dependency closure of the sequoia-ui facade (normal and build
dependencies), orders it so dependencies are published first (dev-dependencies
inside the set are ordered too, because cargo resolves them when packaging),
and publishes every crate whose target version is not already on crates.io.

Workspace members that the facade does not need are skipped:
sequoia-preview, sequoia-seq-lsp, sequoia-test, sequoia-docs-verify and the
paint example.

The default mode is a plan: it prints the exact publish order and exits
without uploading anything. Pass -Execute to publish.

Publishing is permanent. Commit and push the working tree before -Execute.

.PARAMETER Execute
Actually run cargo publish. Without it the script only prints the plan.

.PARAMETER Version
Version to publish. Defaults to the sequoia-ui version from cargo metadata.

.PARAMETER DelaySeconds
Seconds to wait between successful publishes. Defaults to 5. crates.io allows
a burst of 30 new versions, then 1 per minute; 429 responses are retried
automatically using the time from the error message, and transient upload
errors (408/5xx/connection failures) are retried with backoff.

.PARAMETER AllowDirty
Allow publishing from a dirty working tree. Cargo also receives --allow-dirty.

.PARAMETER NoVerify
Pass --no-verify to cargo publish. Not recommended.

.PARAMETER Token
Optional crates.io token. Prefer cargo login or CARGO_REGISTRY_TOKEN so the
token does not end up in shell history.

.EXAMPLE
.\scripts\publish.ps1
Prints the publish plan.

.EXAMPLE
.\scripts\publish.ps1 -Execute
Publishes all required crates in dependency order.
#>
[CmdletBinding()]
param(
    [switch]$Execute,
    [string]$Version = '',
    [int]$DelaySeconds = 5,
    [switch]$AllowDirty,
    [switch]$NoVerify,
    [string]$Token = ''
)

$ErrorActionPreference = 'Stop'
$OutputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

function Invoke-Cargo {
    param([string[]]$CargoArguments)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & cargo @CargoArguments 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    return [pscustomobject]@{
        Output = @($output)
        Code   = $code
        Text   = (@($output) | Out-String)
    }
}

function Get-CrateInfo {
    param([string]$Name)
    $uri = "https://crates.io/api/v1/crates/$Name"
    $headers = @{ 'User-Agent' = 'sequoia-release-script (https://github.com/Nurt-studio/Sequoia-UI)' }
    for ($attempt = 1; $attempt -le 4; $attempt++) {
        try {
            return Invoke-RestMethod -Uri $uri -Headers $headers -Method Get -ErrorAction Stop
        } catch {
            $status = 0
            if ($null -ne $_.Exception.Response) {
                $status = [int]$_.Exception.Response.StatusCode
            }
            if ($status -eq 404) {
                return $null
            }
            if ($status -eq 429 -or $status -ge 500) {
                Start-Sleep -Seconds (30 * $attempt)
                continue
            }
            throw
        }
    }
    throw "crates.io API request failed for $Name after 4 attempts"
}

function Test-Publishable {
    param($Package)
    if ($null -eq $Package.publish) {
        return $true
    }
    if ($Package.publish.Count -eq 0) {
        return $false
    }
    return ($Package.publish -contains 'crates-io')
}

function Test-VersionPublished {
    param($Info, [string]$TargetVersion)
    if ($null -eq $Info) {
        return $false
    }
    foreach ($published in $Info.versions) {
        if ($published.num -eq $TargetVersion) {
            return $true
        }
    }
    return $false
}

$root = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $root
try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo was not found in PATH'
    }
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        throw 'git was not found in PATH'
    }

    $dirty = & git status --porcelain
    if ($dirty) {
        Write-Host 'Working tree has uncommitted changes.' -ForegroundColor Yellow
        if ($Execute -and -not $AllowDirty) {
            throw 'Commit or stash the changes first, or pass -AllowDirty.'
        }
    }

    $metadataText = (& cargo metadata --format-version 1 --no-deps 2>$null | Out-String)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($metadataText)) {
        throw 'cargo metadata failed'
    }
    $metadata = $metadataText | ConvertFrom-Json

    $workspace = @{}
    foreach ($package in $metadata.packages) {
        $workspace[$package.name] = $package
    }
    if (-not $workspace.ContainsKey('sequoia-ui')) {
        throw 'sequoia-ui was not found in the workspace'
    }

    if ([string]::IsNullOrWhiteSpace($Version)) {
        $Version = $workspace['sequoia-ui'].version
    }

    $required = New-Object 'System.Collections.Generic.HashSet[string]'
    $stack = New-Object 'System.Collections.Generic.Stack[string]'
    $stack.Push('sequoia-ui')
    while ($stack.Count -gt 0) {
        $name = $stack.Pop()
        if (-not $required.Add($name)) {
            continue
        }
        $package = $workspace[$name]
        if (-not (Test-Publishable $package)) {
            throw "Required crate $name has publish disabled"
        }
        foreach ($dependency in $package.dependencies) {
            if ($dependency.kind -eq 'dev') {
                continue
            }
            if ($workspace.ContainsKey($dependency.name)) {
                $stack.Push($dependency.name)
            }
        }
    }

    $missingDevDependencies = @()
    foreach ($name in $required) {
        $package = $workspace[$name]
        foreach ($dependency in $package.dependencies) {
            if ($dependency.kind -eq 'dev' -and $workspace.ContainsKey($dependency.name) -and -not $required.Contains($dependency.name)) {
                $missingDevDependencies += "$name -> $($dependency.name)"
            }
        }
    }
    if ($missingDevDependencies.Count -gt 0) {
        throw "These dev-dependencies are outside the publish set and would block cargo publish:`n  $($missingDevDependencies -join "`n  ")"
    }

    $order = New-Object 'System.Collections.Generic.List[string]'
    $visited = @{}
    function Visit-Crate {
        param([string]$Name)
        if ($visited.ContainsKey($Name)) {
            return
        }
        $visited[$Name] = $true
        $package = $workspace[$Name]
        $dependencies = @(
            $package.dependencies |
                Where-Object { $required.Contains($_.name) } |
                ForEach-Object { $_.name } |
                Sort-Object -Unique
        )
        foreach ($dependency in $dependencies) {
            Visit-Crate $dependency
        }
        $order.Add($Name)
    }
    foreach ($name in ($required | Sort-Object)) {
        Visit-Crate $name
    }

    foreach ($name in $order) {
        $package = $workspace[$name]
        if ($package.version -ne $Version) {
            throw "$name has version $($package.version), expected $Version. Bump all crates first."
        }
    }

    $skippedWorkspace = @()
    foreach ($name in ($workspace.Keys | Sort-Object)) {
        if ($required.Contains($name)) {
            continue
        }
        $package = $workspace[$name]
        if ($null -ne $package.publish -and $package.publish.Count -eq 0) {
            $reason = 'publish = false'
        } else {
            $reason = 'not required by sequoia-ui'
        }
        $skippedWorkspace += [pscustomobject]@{ Name = $name; Reason = $reason }
    }

    Write-Host ''
    Write-Host 'SequoiaUI crates.io publish plan' -ForegroundColor Cyan
    Write-Host "Version:          $Version"
    Write-Host 'Root crate:       sequoia-ui'
    Write-Host "Required crates:  $($order.Count)"
    Write-Host "Skipped members:  $($skippedWorkspace.Count)"
    foreach ($skipped in $skippedWorkspace) {
        Write-Host ("  - {0} ({1})" -f $skipped.Name, $skipped.Reason)
    }
    Write-Host ''

    $plan = New-Object 'System.Collections.Generic.List[object]'
    $newCrates = 0
    foreach ($name in $order) {
        $info = Get-CrateInfo $name
        Start-Sleep -Milliseconds 1100
        $alreadyPublished = Test-VersionPublished $info $Version
        $isNew = $null -eq $info
        if ($isNew) {
            $newCrates++
        }
        if ($alreadyPublished) {
            $status = 'already published'
        } elseif ($isNew) {
            $status = 'NEW crate'
        } else {
            $status = 'publish'
        }
        $plan.Add([pscustomobject]@{
            Order    = $plan.Count + 1
            Crate    = $name
            Status   = $status
            IsNew    = $isNew
            Existing = $alreadyPublished
        })
    }

    $plan | Select-Object Order, Crate, Status | Format-Table -AutoSize | Out-Host
    if ($newCrates -gt 0) {
        Write-Host "New crate names in this run: $newCrates (crates.io burst: 5, then 1 per 10 minutes)." -ForegroundColor Yellow
    }

    if (-not $Execute) {
        Write-Host ''
        Write-Host 'Plan only. Re-run with -Execute to publish.' -ForegroundColor Yellow
        Write-Host 'Publishing is permanent; commit and push before publishing.' -ForegroundColor Yellow
        return
    }

    $hasCredentials =
        (-not [string]::IsNullOrWhiteSpace($Token)) -or
        (-not [string]::IsNullOrWhiteSpace($env:CARGO_REGISTRY_TOKEN)) -or
        (Test-Path -LiteralPath (Join-Path $env:USERPROFILE '.cargo\credentials.toml')) -or
        (Test-Path -LiteralPath (Join-Path $env:USERPROFILE '.cargo\credentials'))
    if (-not $hasCredentials) {
        throw 'No cargo credentials found. Run cargo login or set CARGO_REGISTRY_TOKEN.'
    }

    $publishedNow = New-Object 'System.Collections.Generic.List[string]'
    $alreadyThere = New-Object 'System.Collections.Generic.List[string]'
    $newPublished = 0

    foreach ($item in $plan) {
        if ($item.Existing) {
            Write-Host "Skipping $($item.Crate) $Version (already on crates.io)" -ForegroundColor DarkGray
            $alreadyThere.Add($item.Crate)
            continue
        }

        if ($item.IsNew -and $newPublished -ge 5) {
            Write-Host 'New-crate burst exhausted; waiting 10 minutes...' -ForegroundColor Yellow
            Start-Sleep -Seconds 610
            $newPublished = 0
        }

        $cargoArguments = @('publish', '-p', $item.Crate, '--registry', 'crates-io')
        if ($NoVerify) {
            $cargoArguments += '--no-verify'
        }
        if ($AllowDirty) {
            $cargoArguments += '--allow-dirty'
        }
        if (-not [string]::IsNullOrWhiteSpace($Token)) {
            $cargoArguments += '--token'
            $cargoArguments += $Token
        }

        Write-Host "Publishing $($item.Crate) $Version ..." -ForegroundColor Cyan
        $transientAttempt = 0
        while ($true) {
            $result = Invoke-Cargo -CargoArguments $cargoArguments
            if ($result.Code -eq 0) {
                break
            }

            if ($result.Text -match 'already exists on crates\.io index|already uploaded|crate .* already exists') {
                Write-Host "  $($item.Crate) $Version is already on crates.io; continuing." -ForegroundColor DarkGray
                $alreadyThere.Add($item.Crate)
                break
            }

            if ($result.Text -match '429 Too Many Requests|Too Many Requests|too many (updates|new crates)') {
                $wait = 600
                if ($result.Text -match 'Please try again after\s+([^\r\n]+)') {
                    $when = $Matches[1].Trim()
                    try {
                        $retryAt = [datetimeoffset]::Parse($when, [Globalization.CultureInfo]::InvariantCulture)
                        $wait = [int][Math]::Ceiling(($retryAt.UtcDateTime - [datetime]::UtcNow).TotalSeconds) + 10
                        if ($wait -lt 30) {
                            $wait = 30
                        }
                    } catch {
                        $wait = 600
                    }
                }
                Write-Host "  Rate limited. Waiting $wait seconds..." -ForegroundColor Yellow
                Start-Sleep -Seconds $wait
                continue
            }

            if ($result.Text -match 'failed to get a 200 OK response, got (408|502|503|504)|error sending request|connection (closed|reset|aborted)|timed out|timeout|temporary failure|network error') {
                $transientAttempt++
                if ($transientAttempt -gt 4) {
                    throw "cargo publish failed for $($item.Crate) after $transientAttempt transient retries`n$($result.Text)"
                }
                Write-Host '  Transient upload error. Checking crates.io before retrying...' -ForegroundColor Yellow
                Start-Sleep -Seconds 10
                $info = Get-CrateInfo $item.Crate
                if (Test-VersionPublished $info $Version) {
                    Write-Host "  $($item.Crate) $Version is on crates.io after the timeout; continuing." -ForegroundColor DarkGray
                    $alreadyThere.Add($item.Crate)
                    break
                }
                $wait = [Math]::Min(300, 30 * $transientAttempt)
                Write-Host "  Retrying in $wait seconds (attempt $transientAttempt/4)..." -ForegroundColor Yellow
                Start-Sleep -Seconds $wait
                continue
            }

            throw "cargo publish failed for $($item.Crate) (exit $($result.Code))`n$($result.Text)"
        }

        if ($result.Code -eq 0) {
            $publishedNow.Add($item.Crate)
            if ($item.IsNew) {
                $newPublished++
            }
            if ($DelaySeconds -gt 0) {
                Start-Sleep -Seconds $DelaySeconds
            }
        }
    }

    Write-Host ''
    Write-Host 'Publish finished.' -ForegroundColor Green
    Write-Host "Published now: $($publishedNow.Count)"
    foreach ($name in $publishedNow) {
        Write-Host "  + $name"
    }
    Write-Host "Already published: $($alreadyThere.Count)"
    foreach ($name in $alreadyThere) {
        Write-Host "  = $name"
    }
    Write-Host ''
    Write-Host 'docs.rs will build the new versions automatically after crates.io processes them.'
} catch {
    Write-Error $_
    exit 1
} finally {
    Pop-Location
}
