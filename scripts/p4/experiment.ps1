# Capture the board's v1 experiment stream, including incomplete runs.
param(
    [string]$Port = 'COM5',
    [ValidateSet('A','B','C')][string]$Group = 'A',
    [ValidateRange(1, 3)][int]$Rounds = 3,
    [switch]$ResetBoard
)
$ErrorActionPreference = 'Stop'
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.WriteTimeout = 3000
$clock = [Diagnostics.Stopwatch]::StartNew()
function Wait-BoardLine([string]$Pattern, [int]$TimeoutMs = 15000) {
    $end = $clock.ElapsedMilliseconds + $TimeoutMs
    while ($clock.ElapsedMilliseconds -lt $end) {
        $serial.ReadTimeout = [Math]::Max(1, $end - $clock.ElapsedMilliseconds)
        $line = $serial.ReadLine().TrimEnd("`r")
        Write-Host $line
        if ($line -match $Pattern) { return $line }
        if ($line -match '^(ARCEOS_PANIC|panicked at|ERR EXP_)' -or
            ($line -match '^(rst:|ESP-ROM:)' -and $Pattern -notmatch 'READY')) {
            throw "Board failed while waiting for $Pattern : $line"
        }
    }
    throw "Missing $Pattern"
}
function Send-BoardLine([string]$Text) {
    Write-Host "> $Text"
    $serial.WriteLine($Text)
}
try {
    $serial.Open()
    if ($ResetBoard) {
        $serial.RtsEnable = $true
        Start-Sleep -Milliseconds 100
        $serial.DiscardInBuffer()
        $serial.RtsEnable = $false
        $null = Wait-BoardLine '^P4_UART_READY .*transport=uart0-rx-irq' 180000
    }
    Send-BoardLine 'devices'
    $devices = Wait-BoardLine '^P4_DEVICES v=1 '
    if ($devices -notmatch "\bgroup=$Group\b" -or $devices -notmatch '\bexperiment=1\b') { throw $devices }
    Send-BoardLine 'tasks'
    $null = Wait-BoardLine '^P4_TASKS_END v=1'
    Send-BoardLine 'help'
    $null = Wait-BoardLine '^OK commands=help,echo_'
    Send-BoardLine 'status'
    $null = Wait-BoardLine '^Boot checks: scheduler PASS, timers PASS, FreeRTOS demo PASS\.'
    Send-BoardLine 'stop'
    $null = Wait-BoardLine '^No active watch or timer\.'
    # The initial five commands are intentionally back-to-back. A pending
    # doorbell is not evidence that either task switched in. Give both tasks
    # an opportunity to block, then require an actual two-hop sample.
    $irq = [int]($Group -ne 'A')
    $reader = [int]($Group -eq 'B')
    for ($attempt = 0; $attempt -lt 4; $attempt++) {
        Start-Sleep -Milliseconds 150
        Send-BoardLine 'tasks'
        $wake = Wait-BoardLine '^P4_WAKE '
        $null = Wait-BoardLine '^P4_TASKS_END v=1'
        if ($wake -notmatch '^P4_WAKE \(None,') { break }
    }
    if ($wake -notmatch "^P4_WAKE \(Some\(Sample \{ event: [1-9]\d*, irq: $irq, task: \[([1-9]\d*), ([1-9]\d*)\], park: \[[1-9]\d*, [1-9]\d*\], target: \[$irq, $reader\], hart: \[$irq, $reader\], ns: \[([\d, ]+)\] \}\),") {
        throw "Missing or misrouted wake: $wake"
    }
    if ($Matches[1] -eq $Matches[2]) { throw 'Worker and reader must be distinct' }
    $ns = [uint64[]]($Matches[3] -split ', ')
    if ($ns.Length -ne 7 -or !$ns[0]) { throw 'Incomplete wake timestamps' }
    for ($i = 1; $i -lt $ns.Length; $i++) {
        if ($ns[$i] -lt $ns[$i-1]) { throw 'Out-of-order wake timestamps' }
    }
    $lastRun = 0
    for ($round = 1; $round -le $Rounds; $round++) {
        foreach ($case in 'idle','burst') {
            Send-BoardLine "exp start $case"
            $start = Wait-BoardLine '^P4_EXP_START v=1 '
            if ($start -notmatch "\brun=(\d+) group=$Group case=$case period_ms=10 planned=1000 unit=us\b") { throw $start }
            $run = [int]$Matches[1]
            if ($run -le $lastRun) { throw 'Reused run ID' }
            $lastRun = $run
            if ($case -eq 'burst') {
                $payload = (0..399 | ForEach-Object { "load $run {0:D3}`n" -f $_ }) -join ''
                Start-Sleep -Milliseconds 200
                $begin = $clock.ElapsedMilliseconds
                $serial.Write($payload)
                Write-Host "P4_HOST_WRITE run=$run frames=400 bytes=$($payload.Length) start_ms=$begin end_ms=$($clock.ElapsedMilliseconds)"
            }
            $null = Wait-BoardLine "^P4_EXP_DONE v=1 run=$run\b"
            if ($case -eq 'burst') { $serial.WriteLine('') }
            Send-BoardLine 'exp export'
            $endLine = Wait-BoardLine "^P4_EXP_END v=1 run=$run\b"
            if ($endLine -notmatch '\bstate=complete\b') { throw $endLine }
            Send-BoardLine 'echo recovered'
            $null = Wait-BoardLine '^OK echo=recovered '
        }
    }
    Write-Host "P4_HOST_END group=$Group rounds=$Rounds"
} finally {
    $serial.Dispose()
}
