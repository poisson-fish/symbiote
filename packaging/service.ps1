# Run each role at logon under its owner's limited token.
param(
    [Parameter(Mandatory)][ValidateSet('install','start','stop','restart','remove')][string]$Action,
    [string]$State,
    [ValidateSet('worker','gateway')][string]$Role = 'worker'
)
$ErrorActionPreference = 'Stop'
$Owner = [Security.Principal.WindowsIdentity]::GetCurrent()
$Name = "Symbiote-$Role-" + $Owner.User.Value
$Binary = if ($Role -eq 'gateway') { 'symbioted.exe' } else { 'symbiote-worker.exe' }
$Verb = if ($Role -eq 'gateway') { 'serve' } else { 'connect' }
$Executable = Join-Path $PSScriptRoot $Binary
if ($Action -eq 'install') {
    if (-not $State -or -not (Test-Path -LiteralPath $Executable -PathType Leaf)) {
        throw "Install requires $Binary and a private state directory."
    }
    $Directory = Get-Item -LiteralPath $State
    if (-not $Directory.PSIsContainer -or $Directory.FullName.Contains('"')) { throw 'Invalid state directory.' }
    $Command = New-ScheduledTaskAction -Execute $Executable -Argument ('shared ' + $Verb + ' "' + $Directory.FullName + '"')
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
