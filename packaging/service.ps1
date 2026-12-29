# A per-user logon task preserves the Windows worker's owner identity and local consent UI.
param(
    [Parameter(Mandatory)][ValidateSet('install','start','stop','restart','remove')][string]$Action,
    [string]$State
)
$ErrorActionPreference = 'Stop'
$Owner = [Security.Principal.WindowsIdentity]::GetCurrent()
$Name = 'Symbiote-worker-' + $Owner.User.Value
$Executable = Join-Path $PSScriptRoot 'symbiote-worker.exe'
if ($Action -eq 'install') {
    if (-not $State -or -not (Test-Path -LiteralPath $Executable -PathType Leaf)) {
        throw 'Install requires the worker package and a private state directory.'
    }
    $Directory = Get-Item -LiteralPath $State
    if (-not $Directory.PSIsContainer -or $Directory.FullName.Contains('"')) { throw 'Invalid state directory.' }
    $Command = New-ScheduledTaskAction -Execute $Executable -Argument ('shared connect "' + $Directory.FullName + '"')
    $Trigger = New-ScheduledTaskTrigger -AtLogOn -User $Owner.Name
    $Principal = New-ScheduledTaskPrincipal -UserId $Owner.Name -LogonType Interactive -RunLevel Limited
    $Settings = New-ScheduledTaskSettingsSet -RestartInterval (New-TimeSpan -Minutes 1) -RestartCount 5 -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $Name -Action $Command -Trigger $Trigger -Principal $Principal -Settings $Settings -Force | Out-Null
}
if ($Action -in @('stop','restart','remove','install')) {
    Stop-ScheduledTask -TaskName $Name
}
if ($Action -eq 'remove') {
    Unregister-ScheduledTask -TaskName $Name -Confirm:$false
} elseif ($Action -ne 'stop') {
    Start-ScheduledTask -TaskName $Name
}
