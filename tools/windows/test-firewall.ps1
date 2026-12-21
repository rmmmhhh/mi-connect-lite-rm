# Non-elevated scope tests. Only the pure address calculation is invoked.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'setup-firewall.ps1')
$cases = @(
    @('192.168.5.14',24,'192.168.5.0/24'),
    @('10.0.2.15',24,'10.0.2.0/24'),
    @('172.31.71.25',20,'172.31.64.0/20'),
    @('192.168.5.193',26,'192.168.5.192/26'),
    @('10.12.23.150',23,'10.12.22.0/23'),
    @('172.16.0.1',12,'172.16.0.0/12'),
    @('192.168.5.14',15,$null),
    @('10.0.0.1',0,$null),
    @('172.32.1.2',24,$null),
    @('203.0.113.22',24,$null),
    @('169.254.1.5',16,$null),
    @('127.0.0.1',8,$null),
    @('10.1.2.3',32,$null)
)
foreach ($case in $cases) {
    $result = Get-LanScope $case[0] $case[1]
    if ($result -ne $case[2]) { throw "Scope mismatch: $case -> $result" }
}
Write-Output "Passed $($cases.Count) local subnet checks."
