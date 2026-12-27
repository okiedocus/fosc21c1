# Sets the ESP32 (tools\esp32-signal) to several square waves and measures each with
# the scope: probe of CH1 on GPIO 4, its clip on GND. Close the app first.
param([string]$Port = 'COM4', [string[]]$Signals = @('1000 25', '2000 90', '5000 10', '10000 50'))

$exe = Join-Path $PSScriptRoot '..\target\release\fosc21c1.exe'
$serial = New-Object System.IO.Ports.SerialPort $Port, 115200
$serial.DtrEnable = $false
$serial.RtsEnable = $false
$serial.Open()
try {
    Start-Sleep -Milliseconds 1500 # opening the port can restart the ESP32
    foreach ($signal in $Signals) {
        $serial.DiscardInBuffer()
        $serial.Write("$signal`n")
        Start-Sleep -Milliseconds 200
        $reply = $serial.ReadExisting().Trim()
        "`nESP32: $reply"
        if ($reply -notlike 'OK*') { throw 'The ESP32 did not accept the signal' }
        $hz, $percent = $signal -split ' '
        # The pipe makes PowerShell wait: the release version is not a console program.
        & $exe --signal $hz $percent | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'The measurement failed' }
    }
} finally { $serial.Close() }
