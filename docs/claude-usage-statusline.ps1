# Opt in by running this from the Claude Code status line. See the Usage widgets guide.
param(
    [string] $StatusLineJson,
    [switch] $SnapshotOnly
)

function Save-UsageSnapshot($limits) {
    if (![IO.Path]::IsPathRooted($env:LOCALAPPDATA)) { return }
    $dir = Join-Path $env:LOCALAPPDATA 'HarborDock'
    $file = Join-Path $dir 'claude-usage.json'
    $lock = [Threading.Mutex]::new($false, 'Local\NotAnotherDockClaudeUsage')
    $held = $false
    try {
        try { $held = $lock.WaitOne(0) }
        catch [Threading.AbandonedMutexException] { $held = $true }
        if (!$held) { return }

        $observed = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        $previous = $null
        if ([IO.File]::Exists($file) -and [IO.FileInfo]::new($file).Length -le 8192) {
            try { $previous = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($file)) -ErrorAction Stop }
            catch { $previous = $null }
        }
        if ($previous.observed_at -is [ValueType]) {
            $age = $observed - $previous.observed_at
            if ($age -ge 0 -and $age -lt 15) { return }
            if ($age -ge 0 -and $age -lt 300) {
                $same = $true
                foreach ($name in @('five_hour', 'seven_day')) {
                    $before = $previous.rate_limits.$name
                    $after = $limits[$name]
                    if ($before.used_percentage -ne $after.used_percentage -or $before.resets_at -ne $after.resets_at) {
                        $same = $false
                        break
                    }
                }
                if ($same) { return }
            }
        }

        $json = @{ observed_at = $observed; rate_limits = $limits } | ConvertTo-Json -Depth 4 -Compress
        $null = [IO.Directory]::CreateDirectory($dir)
        $temporary = Join-Path $dir ('claude-usage-' + [Guid]::NewGuid().ToString('N') + '.tmp')
        try {
            [IO.File]::WriteAllText($temporary, $json, [Text.UTF8Encoding]::new($false))
            if (![IO.File]::Exists($file)) {
                try { [IO.File]::Move($temporary, $file) }
                catch [IO.IOException] { if (![IO.File]::Exists($file)) { throw } }
            }
            if ([IO.File]::Exists($temporary)) {
                [IO.File]::Replace($temporary, $file, [NullString]::Value)
            }
        } finally {
            [IO.File]::Delete($temporary)
        }
    } finally {
        if ($held) { $lock.ReleaseMutex() }
        $lock.Dispose()
    }
}

try {
    if (!$PSBoundParameters.ContainsKey('StatusLineJson')) {
        $StatusLineJson = [Console]::In.ReadToEnd()
    }
    $payload = ConvertFrom-Json -InputObject $StatusLineJson -ErrorAction Stop
    $limits = [ordered]@{}
    $labels = @()
    foreach ($name in @('five_hour', 'seven_day')) {
        $window = $payload.rate_limits.$name
        $used = $window.used_percentage
        if ($used -isnot [ValueType] -or $used -is [bool] -or $used -lt 0 -or $used -gt 100) {
            continue
        }
        $reset = $window.resets_at
        if (($reset -isnot [int] -and $reset -isnot [long]) -or $reset -le 0) {
            $reset = $null
        }
        $limits[$name] = @{ used_percentage = $used; resets_at = $reset }
        $duration = if ($name -eq 'five_hour') { '5h' } else { '7d' }
        $labels += "$duration $used%"
    }
    if ($limits.Count -eq 0) {
        return
    }

    Save-UsageSnapshot $limits
    if (!$SnapshotOnly) {
        Write-Output ($labels -join ' | ')
    }
} catch {
    if (!$SnapshotOnly) {
        Write-Output 'Claude usage unavailable'
    }
}
