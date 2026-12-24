# Requires exclusive port ownership. Only reads the TF card.
param(
    [string]$Port = 'COM5',
    [int]$BootTimeoutSeconds = 180,
    [switch]$AlreadyBooted,
    [switch]$NoCard,
    [switch]$SingleCore,
    [switch]$RecoveryOnly
)
$ErrorActionPreference = 'Stop'
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.WriteTimeout = 3000
$reader = if ($SingleCore) { 0 } else { 1 }

function Wait-Line([string]$Pattern, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt $TimeoutMs) {
        $serial.ReadTimeout = [int][Math]::Max(1, $TimeoutMs - $clock.ElapsedMilliseconds)
        try { $line = $serial.ReadLine().TrimEnd("`r") } catch [TimeoutException] { break }
        Write-Host $line
        if ($line -match '^(panicked at |ARCEOS_PANIC)') { throw $line }
        if ($line -match $Pattern) { return $line }
    }
    throw "Missing line matching $Pattern"
}

function Send-Line([string]$Command, [string]$Expected) {
    Write-Host "> $Command"
    $serial.Write($Command + "`n")
    if ($Expected) { return Wait-Line $Expected 5000 }
}

function Start-Run([string]$Command, [string]$Mode, [string]$Kind = 'normal') {
    $line = Send-Line $Command "^P4_IO_START run=\d+ mode=$Mode .*read_hart=$reader check_hart=0 .*start_kind=$Kind$|^ERR "
    if ($line -notmatch 'run=(\d+)') { throw "Failed start: $line" }
    return [int]$Matches[1]
}

function Wait-Result([int]$Run, [string]$Mode, [string]$Outcome) {
    # The single-hart UART can take longer to export all 300 samples.
    $result = Wait-Line "^P4_IO_RESULT run=$Run " 30000
    if ($result -notmatch " mode=$Mode result=$Outcome ") { throw "Unexpected result: $result" }
    if ($Outcome -ne 'error' -and $result -notmatch ' errors=0 error=- queue_free=2$') { throw "Incomplete drain: $result" }
    if ($Outcome -eq 'pass' -and $Mode -ne 'idle' -and $result -notmatch ' verified_bytes=[1-9]\d* ') {
        throw "No verified I/O: $result"
    }
    return $result
}

try {
    $serial.Open()
    if (-not $AlreadyBooted) {
        $serial.DtrEnable = $false
        $serial.RtsEnable = $true
        Start-Sleep -Milliseconds 100
        $serial.DiscardInBuffer()
        $serial.RtsEnable = $false
        $null = Wait-Line '^P4_UART_READY .*transport=uart0-rx-irq$' ($BootTimeoutSeconds * 1000)
    }
    $null = Send-Line 'help' '^I/O: io run idle\|cpu\|gdma '
    $null = Wait-Result (Start-Run 'io run idle' 'idle') 'idle' 'pass'
    if ($NoCard) {
        $null = Send-Line 'sd info' '^OK sd=no_response '
        $empty = Wait-Result (Start-Run 'io run cpu' 'cpu') 'cpu' 'error'
        if ($empty -notmatch ' verified_bytes=0 .* errors=1 error=identify queue_free=2$') {
            throw "Unexpected missing-card behavior: $empty"
        }
        $null = Wait-Result (Start-Run 'io run idle' 'idle') 'idle' 'pass'
        $null = Send-Line 'echo io-no-card-recovered' '^OK echo=io-no-card-recovered '
        Write-Host 'P4_IO_EMPTY_OK'
    } else {
        $null = Send-Line 'sd info' '^OK sd=ready blocks=30535680 '
        if (-not $RecoveryOnly) {
            $null = Wait-Result (Start-Run 'io run cpu' 'cpu') 'cpu' 'pass'
            $null = Wait-Result (Start-Run 'io run gdma' 'gdma') 'gdma' 'pass'
        }
        $null = Wait-Result (Start-Run 'io test-timeout' 'gdma' 'timeout_probe') 'gdma' 'timeout'
        $null = Wait-Result (Start-Run 'io run gdma' 'gdma') 'gdma' 'pass'
        # Queue status and stop together, after the board acknowledges the run.
        $run = Start-Run 'io run gdma' 'gdma'
        $serial.Write("status`nstop`n")
        $null = Wait-Line "^P4_IO_STATUS run=$run mode=gdma state=running " 5000
        $null = Wait-Line '^OK io=draining ' 5000
        $null = Wait-Result $run 'gdma' 'cancelled'
        $null = Wait-Result (Start-Run 'io run gdma' 'gdma') 'gdma' 'pass'
        $null = Send-Line 'echo io-recovered' '^OK echo=io-recovered '
        Write-Host "P4_IO_CARD_OK reader_hart=$reader"
    }
} finally {
    $serial.Dispose()
}
