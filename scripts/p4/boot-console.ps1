# ESP32-P4 boot-to-console timing on one COM port. Read-only: RTS reset, no flash write.
param(
    [string]$Port = 'COM5',
    [ValidateRange(1, 100)][int]$Runs = 5,
    [ValidateRange(1, 600)][int]$BootTimeoutSeconds = 180
)

$ErrorActionPreference = 'Stop'
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.ReadTimeout = 50
$serial.WriteTimeout = 3000
$failed = $false

try {
    for ($run = 1; $run -le $Runs; $run++) {
        $serial.Open()
        $serial.DtrEnable = $false
        $serial.RtsEnable = $true
        Start-Sleep -Milliseconds 100
        $serial.DiscardInBuffer()
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $serial.RtsEnable = $false

        $line = ''
        $lineStartMs = $null
        $firstByteMs = $null
        $readyMs = $null
        $sendMs = $null
        $helpMs = $null
        $sent = $false
        $sawFirstHelpPhase = $false
        $replySeenAt = $null
        Write-Output "=== run $run port=$Port ==="

        while ($clock.ElapsedMilliseconds -lt ($BootTimeoutSeconds * 1000)) {
            if ($null -ne $replySeenAt -and
                ($sawFirstHelpPhase -or ($clock.ElapsedMilliseconds - $replySeenAt) -gt 500)) {
                break
            }
            try { $byte = $serial.ReadByte() } catch [TimeoutException] { continue }
            if ($byte -lt 0) { continue }
            $ms = $clock.Elapsed.TotalMilliseconds
            if ($null -eq $firstByteMs) { $firstByteMs = $ms }

            if ($byte -eq 10) {
                $stamp = if ($null -eq $lineStartMs) { 0 } else { $lineStartMs }
                Write-Output ("[t={0:F1}ms] {1}" -f $stamp, $line)
                if ($line -match '^P4_BOOT_PHASE phase=first_help ') { $sawFirstHelpPhase = $true }
                if ($line -match '^Serial console ready') {
                    $readyMs = $lineStartMs
                    if (-not $sent) {
                        $sendMs = $clock.Elapsed.TotalMilliseconds
                        $bytes = [Text.Encoding]::UTF8.GetBytes("help`n")
                        $serial.Write($bytes, 0, $bytes.Length)
                        $sent = $true
                        Write-Output ("[t={0:F1}ms] > help" -f $sendMs)
                    }
                }
                if ($sent -and $null -eq $helpMs -and $line -match '^(OK commands=|Live: )') {
                    $helpMs = $lineStartMs
                    $replySeenAt = $clock.ElapsedMilliseconds
                }
                $line = ''
                $lineStartMs = $null
            } elseif ($byte -ne 13) {
                if ($null -eq $lineStartMs) { $lineStartMs = $ms }
                $line += [char]$byte
            }
        }

        $readyToHelp = if ($null -ne $helpMs -and $null -ne $readyMs) {
            $helpMs - $readyMs
        } else { $null }
        $format = { param($v) if ($null -eq $v) { 'NA' } else { '{0:F1}' -f $v } }
        Write-Output ("BOOT_CONSOLE_RUN run={0} first_byte_ms={1} ready_ms={2} help_reply_ms={3} ready_to_help_ms={4}" -f `
            $run, (& $format $firstByteMs), (& $format $readyMs), (& $format $helpMs), (& $format $readyToHelp))
        if ($null -eq $readyMs -or $null -eq $helpMs) { $failed = $true }
        $serial.Close()
        Start-Sleep -Milliseconds 500
    }
} finally {
    if ($serial.IsOpen) { $serial.Close() }
    $serial.Dispose()
}
if ($failed) { throw "One or more runs missed 'Serial console ready' or the first help reply" }
