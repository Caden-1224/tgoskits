# ESP32-P4 UART0 poll/IRQ benchmark host driver (#51).
# Replays idle, steady numbered echo, and burst+recovery against one board
# image. Board-side timing comes from P4_BENCH_REPORT; host round-trip is
# measured independently from write to complete reply line.
param(
    [string]$Port = 'COM5',
    [ValidateRange(1, 300)][int]$BootTimeoutSeconds = 180,
    [ValidateRange(1, 2000)][int]$SteadyCommands = 450,
    [ValidateRange(1, 2000)][int]$BurstCommands = 400,
    [ValidateRange(1, 200)][int]$RecoveryCommands = 20
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$serial = [IO.Ports.SerialPort]::new($Port, 115200, [IO.Ports.Parity]::None, 8, [IO.Ports.StopBits]::One)
$serial.ReadBufferSize = 65536
$serial.WriteBufferSize = 65536
$serial.ReadTimeout = 100
$serial.WriteTimeout = 10000
$serial.Encoding = [Text.Encoding]::ASCII
$clock = [Diagnostics.Stopwatch]::StartNew()
$freq = [double][Diagnostics.Stopwatch]::Frequency

$script:LineUs = New-Object 'System.Collections.Generic.List[int64]'
$script:LineText = New-Object 'System.Collections.Generic.List[string]'
$script:Summaries = New-Object 'System.Collections.Generic.List[string]'
$script:RxBuf = New-Object Text.StringBuilder
$script:Flushed = $false
$script:TimeoutCount = 0

function Now-Us {
    return [int64]($clock.ElapsedTicks * 1000000.0 / $freq)
}

function Add-Line([string]$Line) {
    $script:LineUs.Add((Now-Us))
    $script:LineText.Add($Line)
}

function Add-Output([string]$Text) {
    $script:Summaries.Add($Text)
}

function Pump-Serial {
    while ($serial.BytesToRead -gt 0) {
        $chunk = $serial.ReadExisting()
        if ([string]::IsNullOrEmpty($chunk)) { break }
        [void]$script:RxBuf.Append($chunk)
        $text = $script:RxBuf.ToString()
        $start = 0
        while (($pos = $text.IndexOf("`n", $start)) -ge 0) {
            $line = $text.Substring($start, $pos - $start).TrimEnd("`r")
            Add-Line $line
            $start = $pos + 1
        }
        if ($start -gt 0) {
            [void]$script:RxBuf.Clear()
            [void]$script:RxBuf.Append($text.Substring($start))
        }
    }
}

function Wait-LineFrom([int]$FromIndex, [string]$Pattern, [int]$TimeoutMs) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($watch.ElapsedMilliseconds -lt $TimeoutMs) {
        Pump-Serial
        for ($i = $FromIndex; $i -lt $script:LineText.Count; $i++) {
            if ($script:LineText[$i] -match $Pattern) { return $i }
        }
        [Threading.Thread]::SpinWait(200)
    }
    $script:TimeoutCount += 1
    throw "Timeout after ${TimeoutMs} ms: Missing line: $Pattern"
}

function Send-Text([string]$Text) {
    $bytes = [Text.Encoding]::ASCII.GetBytes($Text)
    $serial.Write($bytes, 0, $bytes.Length)
}

function Send-Bytes([byte[]]$Bytes) {
    $serial.Write($Bytes, 0, $Bytes.Length)
}

function Percentile($Sorted, [double]$P) {
    if ($Sorted.Count -eq 0) { return 0 }
    $rank = [int][Math]::Ceiling($Sorted.Count * $P / 100.0)
    if ($rank -lt 1) { $rank = 1 }
    if ($rank -gt $Sorted.Count) { $rank = $Sorted.Count }
    return $Sorted[$rank - 1]
}

function Add-HostRtt([string]$Case, $Samples) {
    $sorted = @($Samples | Sort-Object)
    $n = $sorted.Count
    if ($n -eq 0) {
        Add-Output "P4_BENCH_HOST_RTT case=$Case samples=0 p50_us=na p99_us=na max_us=na"
        return
    }
    $p50 = [int64](Percentile $sorted 50)
    $p99 = [int64](Percentile $sorted 99)
    $max = [int64]$sorted[$n - 1]
    Add-Output "P4_BENCH_HOST_RTT case=$Case samples=$n p50_us=$p50 p99_us=$p99 max_us=$max"
}

function Count-Lines([int]$From, [int]$To, [string]$Pattern) {
    $count = 0
    for ($i = $From; $i -lt $To; $i++) {
        if ($script:LineText[$i] -match $Pattern) { $count++ }
    }
    return $count
}

function Get-Mode {
    for ($i = 0; $i -lt $script:LineText.Count; $i++) {
        if ($script:LineText[$i] -match '^P4_UART_BENCH_READY mode=(irq|poll) ') {
            return $Matches[1]
        }
    }
    return 'unknown'
}

function Run-Idle {
    $idx = $script:LineText.Count
    Send-Text "bench start idle`n"
    $null = Wait-LineFrom $idx '^OK bench=start case=idle reply_us=\d+$' 5000
    $phase = $script:LineText.Count
    Add-Output 'P4_BENCH_HOST_INPUT case=idle bytes=0 rate_bps=0 pattern=none window_ms=10000'
    $phaseClock = [Diagnostics.Stopwatch]::StartNew()
    while ($phaseClock.ElapsedMilliseconds -lt 10500) {
        Pump-Serial
        Start-Sleep -Milliseconds 1
    }
    $reportIdx = $script:LineText.Count
    Send-Text "bench report`n"
    $null = Wait-LineFrom $reportIdx '^P4_BENCH_REPORT_OK mode=(irq|poll) case=idle$' 5000
    $overflow = Count-Lines $phase $reportIdx '^P4_UART_RX_OVERFLOW '
    Add-Output "P4_BENCH_HOST_RESULT case=idle input_bytes=0 loss=0 duplicate=0 reordered=0 overflow_lines=$overflow host_rtt_samples=0"
    return $overflow
}

function Run-Steady {
    $idx = $script:LineText.Count
    Send-Text "bench start steady`n"
    $null = Wait-LineFrom $idx '^OK bench=start case=steady reply_us=\d+$' 5000
    $phase = $script:LineText.Count
    $startTicks = $clock.ElapsedTicks
    $endTicks = $startTicks + [int64](10500 * $freq / 1000)
    $sendUs = New-Object 'int64[]' $SteadyCommands
    $sent = 0
    while ($clock.ElapsedTicks -lt $endTicks) {
        if ($sent -lt $SteadyCommands) {
            $target = $startTicks + [int64]($sent * 20 * $freq / 1000)
            if ($clock.ElapsedTicks -ge $target) {
                $text = ("echo S{0:D3}`r`n" -f $sent)
                $sendUs[$sent] = Now-Us
                Send-Text $text
                $sent++
            }
        }
        Pump-Serial
        [Threading.Thread]::SpinWait(100)
    }
    $reportIdx = $script:LineText.Count
    Send-Text "bench report`n"
    $null = Wait-LineFrom $reportIdx '^P4_BENCH_REPORT_OK mode=(irq|poll) case=steady$' 30000
    $seen = @{}
    $duplicates = 0
    $reordered = 0
    $prev = -1
    $rtts = New-Object 'System.Collections.Generic.List[double]'
    $lastScan = $phase
    for ($i = $phase; $i -lt $reportIdx; $i++) {
        if ($script:LineText[$i] -match '^OK echo=S(\d{3}) reply_us=\d+$') {
            $seq = [int]$Matches[1]
            if ($seq -ge $SteadyCommands) { continue }
            if ($seen.ContainsKey($seq)) { $duplicates++ }
            else {
                $seen[$seq] = $true
                $rtts.Add([double]($script:LineUs[$i] - $sendUs[$seq]))
            }
            if ($seq -lt $prev) { $reordered++ }
            $prev = $seq
        }
    }
    $missing = $SteadyCommands - $seen.Count
    $overflow = Count-Lines $phase $reportIdx '^P4_UART_RX_OVERFLOW '
    $inputBytes = $SteadyCommands * 11
    Add-Output ("P4_BENCH_HOST_INPUT case=steady bytes={0} window_ms=10500 offered_rate_bps={1} pattern=""echo S%03d\r\n x{2} @20ms""" -f $inputBytes, [int]($inputBytes * 1000.0 / 10500.0), $SteadyCommands)
    Add-Output ("P4_BENCH_HOST_RESULT case=steady commands={0} completed={1} input_bytes={2} loss={3} duplicate={4} reordered={5} overflow_lines={6} host_rtt_samples={7}" -f $SteadyCommands, $seen.Count, $inputBytes, $missing, $duplicates, $reordered, $overflow, $seen.Count)
    Add-HostRtt 'steady' $rtts
    return @($missing, $duplicates, $reordered, $overflow)
}

function Run-Burst {
    $idx = $script:LineText.Count
    Send-Text "bench start burst`n"
    $null = Wait-LineFrom $idx '^OK bench=start case=burst reply_us=\d+$' 5000
    $phase = $script:LineText.Count
    $phaseStart = $clock.ElapsedTicks
    $builder = New-Object Text.StringBuilder
    for ($i = 0; $i -lt $BurstCommands; $i++) {
        [void]$builder.Append(("echo B{0:D3}`r`n" -f $i))
    }
    $burstBytes = [Text.Encoding]::ASCII.GetBytes($builder.ToString())
    Add-Output ("P4_BENCH_HOST_INPUT case=burst bytes={0} window_ms=10500 offered_rate_bps={1} pattern=""echo B%03d\r\n x{2} one-write""" -f $burstBytes.Length, [int]($burstBytes.Length * 1000.0 / 10500.0), $BurstCommands)
    $burstStart = $clock.ElapsedTicks
    Send-Bytes $burstBytes
    $lastCount = $script:LineText.Count
    $lastChange = $clock.ElapsedTicks
    while ($true) {
        Pump-Serial
        $nowTicks = $clock.ElapsedTicks
        if ($script:LineText.Count -ne $lastCount) {
            $lastCount = $script:LineText.Count
            $lastChange = $nowTicks
        }
        if (($nowTicks - $lastChange) -gt (5000 * $freq / 1000) -and
            ($nowTicks - $burstStart) -gt (5500 * $freq / 1000)) { break }
        if (($nowTicks - $burstStart) -gt (15000 * $freq / 1000)) { break }
        [Threading.Thread]::SpinWait(200)
    }
    $burstEnd = $script:LineText.Count
    # An overflow leaves the parser discarding the tail of a partial line
    # until the next LF. Send one resync newline before numbered recovery so
    # R000 is never consumed as that discarded tail. If discarding was
    # already clear, the board answers ERR EMPTY_COMMAND just outside the
    # measured burst range.
    Send-Text "`n"
    $resyncWait = [Diagnostics.Stopwatch]::StartNew()
    while ($resyncWait.ElapsedMilliseconds -lt 300) {
        Pump-Serial
        [Threading.Thread]::SpinWait(200)
    }
    $seen = @{}
    $order = New-Object 'System.Collections.Generic.List[int]'
    $valid = 0
    $overflow = 0
    $errors = 0
    $malformed = 0
    for ($i = $phase; $i -lt $burstEnd; $i++) {
        $line = $script:LineText[$i]
        if ($line -match '^OK echo=B(\d{3}) reply_us=\d+$') {
            $seq = [int]$Matches[1]
            if ($seq -lt $BurstCommands) {
                $valid++
                $order.Add($seq)
                $seen[$seq] = $true
            } else { $malformed++ }
        } elseif ($line -match '^P4_UART_RX_OVERFLOW ') {
            $overflow++
        } elseif ($line -match '^ERR ') {
            $errors++
        } elseif ($line.Length -gt 0) {
            $malformed++
        }
    }
    $duplicates = $valid - $seen.Count
    $missing = $BurstCommands - $seen.Count
    $reordered = 0
    $prev = -1
    foreach ($seq in $order) {
        if ($seq -le $prev) { $reordered++ }
        $prev = $seq
    }
    Add-Output ("P4_BENCH_HOST_BURST expected={0} valid={1} unique={2} missing={3} duplicates={4} reordered={5} overflow_lines={6} errors={7} malformed={8}" -f $BurstCommands, $valid, $seen.Count, $missing, $duplicates, $reordered, $overflow, $errors, $malformed)

    $recoveryStart = $script:LineText.Count
    $recRtts = New-Object 'System.Collections.Generic.List[double]'
    $scan = $recoveryStart
    for ($i = 0; $i -lt $RecoveryCommands; $i++) {
        $text = ("echo R{0:D3}`r`n" -f $i)
        $sendAt = Now-Us
        Send-Text $text
        $pattern = ("^OK echo=R{0:D3} reply_us=\d+$" -f $i)
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $found = $false
        while ($watch.ElapsedMilliseconds -lt 8000) {
            Pump-Serial
            while ($scan -lt $script:LineText.Count) {
                if ($script:LineText[$scan] -match $pattern) {
                    $recRtts.Add([double]($script:LineUs[$scan] - $sendAt))
                    $scan++
                    $found = $true
                    break
                }
                $scan++
            }
            if ($found) { break }
            [Threading.Thread]::SpinWait(200)
        }
        if (-not $found) { throw "Recovery missing reply R{0:D3}" -f $i }
    }
    $recoveryEnd = $script:LineText.Count
    $recSeen = @{}
    $recOrder = New-Object 'System.Collections.Generic.List[int]'
    $recLines = 0
    for ($i = $recoveryStart; $i -lt $recoveryEnd; $i++) {
        if ($script:LineText[$i] -match '^OK echo=R(\d{3}) reply_us=\d+$') {
            $seq = [int]$Matches[1]
            if ($seq -lt $RecoveryCommands) { $recSeen[$seq] = $true; $recOrder.Add($seq); $recLines++ }
        }
    }
    $recMissing = $RecoveryCommands - $recSeen.Count
    $recDuplicates = $recLines - $recSeen.Count
    $recReordered = 0
    $prev = -1
    foreach ($seq in $recOrder) {
        if ($seq -le $prev) { $recReordered++ }
        $prev = $seq
    }
    Add-Output ("P4_BENCH_HOST_INPUT case=burst-recovery bytes={0} rate_bps={1} pattern=""echo R%03d\r\n x{2} sequential""" -f ($RecoveryCommands * 11), [int]($RecoveryCommands * 11 * 1000.0 / 10500.0), $RecoveryCommands)
    Add-Output ("P4_BENCH_HOST_RESULT case=burst expected={0} received={1} missing={2} duplicate={3} reordered={4} overflow_lines={5} recovery={6}/{7} recovery_duplicate={8} recovery_reordered={9}" -f $BurstCommands, $valid, $missing, $duplicates, $reordered, $overflow, $recSeen.Count, $RecoveryCommands, $recDuplicates, $recReordered)
    Add-HostRtt 'burst-recovery' $recRtts

    while (($clock.ElapsedTicks - $phaseStart) -lt (10500 * $freq / 1000)) {
        Pump-Serial
        [Threading.Thread]::SpinWait(200)
    }
    $reportIdx = $script:LineText.Count
    Send-Text "bench report`n"
    $null = Wait-LineFrom $reportIdx '^P4_BENCH_REPORT_OK mode=(irq|poll) case=burst$' 30000
    return @($recMissing, $recDuplicates, $recReordered, $duplicates, $reordered, $valid, $missing, $overflow)
}

function Flush-Output {
    if ($script:Flushed) { return }
    $script:Flushed = $true
    $out = New-Object Text.StringBuilder
    for ($i = 0; $i -lt $script:LineText.Count; $i++) {
        [void]$out.AppendFormat("[{0,10} us] {1}`n", $script:LineUs[$i], $script:LineText[$i])
    }
    foreach ($line in $script:Summaries) { [void]$out.AppendLine($line) }
    [Console]::Out.Write($out.ToString())
}

try {
    $serial.Open()
    $serial.DtrEnable = $false
    $serial.RtsEnable = $true
    Start-Sleep -Milliseconds 100
    $serial.DiscardInBuffer()
    $serial.RtsEnable = $false

    $null = Wait-LineFrom 0 '^P4_UART_BENCH_READY mode=(irq|poll) ' ($BootTimeoutSeconds * 1000)
    $mode = Get-Mode
    $idleOverflow = Run-Idle
    $steady = Run-Steady
    $burst = Run-Burst
    # Burst overload may lose commands, but only when overflow was observed;
    # any delivered burst reply must stay unique/ordered, and recovery must be
    # complete, unique, ordered, and free of unobserved loss.
    $burstSilentLoss = ($burst[6] -gt 0 -and $burst[7] -eq 0)
    $failed = ($idleOverflow -ne 0) -or ($steady[0] -ne 0) -or ($steady[1] -ne 0) -or ($steady[2] -ne 0) -or ($steady[3] -ne 0) -or ($burst[0] -ne 0) -or ($burst[1] -ne 0) -or ($burst[2] -ne 0) -or ($burst[3] -ne 0) -or ($burst[4] -ne 0) -or ($burst[5] -eq 0) -or $burstSilentLoss
    Add-Output "P4_BENCH_HOST_TIMEOUTS total=$($script:TimeoutCount)"
    if ($failed) {
        Add-Output "P4_BENCH_ALL_FAIL mode=$mode idle_overflow=$idleOverflow steady_loss=$($steady[0]) steady_dup=$($steady[1]) steady_reorder=$($steady[2]) steady_overflow=$($steady[3]) burst_valid=$($burst[5]) burst_missing=$($burst[6]) burst_overflow=$($burst[7]) burst_dup=$($burst[3]) burst_reorder=$($burst[4]) recovery_missing=$($burst[0]) recovery_dup=$($burst[1]) recovery_reorder=$($burst[2])"
    } else {
        Add-Output "P4_BENCH_ALL_OK mode=$mode idle=1 steady=$SteadyCommands burst_expected=$BurstCommands burst_valid=$($burst[5]) burst_missing=$($burst[6]) burst_overflow=$($burst[7]) recovery=$RecoveryCommands"
    }
    Flush-Output
    if ($failed) { exit 1 }
} catch {
    Flush-Output
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
} finally {
    $serial.Dispose()
}
