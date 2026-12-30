# Run the Symbiote agent at logon under its owner's limited token.
param(
    [Parameter(Mandatory)][ValidateSet('install','start','stop','restart','remove')][string]$Action,
    [string]$State = (Join-Path $HOME '.symbiote')
)
$ErrorActionPreference = 'Stop'
$Owner = [Security.Principal.WindowsIdentity]::GetCurrent()
$Name = "Symbiote-Agent-" + $Owner.User.Value
$Executable = Join-Path $PSScriptRoot 'symbioted.exe'
if ($Action -eq 'install') {
    if (-not (Test-Path -LiteralPath $Executable -PathType Leaf)) {
        throw "Install requires symbioted.exe in the same folder."
    }
    if (-not (Test-Path -LiteralPath $State)) { New-Item -ItemType Directory -Path $State | Out-Null }
    $Directory = Get-Item -LiteralPath $State
    if (-not $Directory.PSIsContainer -or $Directory.FullName.Contains('"')) { throw 'Invalid state directory.' }
    $Command = New-ScheduledTaskAction -Execute $Executable -Argument ('up "' + $Directory.FullName + '"')
    $Trigger = New-ScheduledTaskTrigger -AtLogOn -User $Owner.Name
    $Principal = New-ScheduledTaskPrincipal -UserId $Owner.Name -LogonType Interactive -RunLevel Limited
    $Settings = New-ScheduledTaskSettingsSet -RestartInterval (New-TimeSpan -Minutes 1) -RestartCount 5 -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $Name -Action $Command -Trigger $Trigger -Principal $Principal -Settings $Settings -Force | Out-Null
}
if ($Action -in @('stop','restart','remove','install')) {
    Stop-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue
}
if ($Action -eq 'remove') {
    Unregister-ScheduledTask -TaskName $Name -Confirm:$false -ErrorAction SilentlyContinue
} elseif ($Action -ne 'stop') {
    Start-ScheduledTask -TaskName $Name
}
