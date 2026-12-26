[CmdletBinding()]
param(
    [ValidateSet('Up', 'Start', 'Stop', 'Status', 'Reset', 'Down')]
    [string]$Command = 'Status'
)
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 or higher is required.' }


$ErrorActionPreference = 'Stop'
$ComposeFile = Join-Path $PSScriptRoot '..\..\deploy\test-clusters\docker-compose.yml'
$Priority134Data = Join-Path $PSScriptRoot '..\..\.cache\test_runs\priority134_postgres'

function Invoke-Compose {
    param([string[]]$ComposeArgs)
    docker compose -f $ComposeFile @ComposeArgs
    if ($LASTEXITCODE -ne 0) {
        throw "docker compose $($ComposeArgs -join ' ') failed with exit code $LASTEXITCODE"
    }
}

function Remove-ClusterState {
    Invoke-Compose @('down', '-v', '--remove-orphans')
    if (Test-Path $Priority134Data) {
        Get-ChildItem -LiteralPath $Priority134Data -Force |
            Remove-Item -Recurse -Force
        Write-Host "Cleaned $Priority134Data"
    }
}

switch ($Command) {
    'Up' {
        Invoke-Compose @('up', '-d', '--wait')
    }
    'Start' {
        Invoke-Compose @('start')
        Invoke-Compose @('ps')
    }
    'Stop' {
        Invoke-Compose @('stop')
    }
    'Status' {
        Invoke-Compose @('ps')
    }
    'Reset' {
        Write-Host 'Resetting both clusters to a fresh initdb state...'
        Remove-ClusterState
        Invoke-Compose @('up', '-d', '--wait')
    }
    'Down' {
        Write-Host 'Tearing down both clusters and removing all cluster state...'
        Remove-ClusterState
    }
}
