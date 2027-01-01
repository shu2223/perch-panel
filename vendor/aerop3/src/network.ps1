# Embedded in aerop3.exe. No config values are interpolated into script text.
$env:PSModulePath = "$PSHOME\Modules"
$ErrorActionPreference = 'Stop'
$dev = $env:P3_DEV
$tag = "AeroP3-$dev-$env:P3_PID"
$guard = $env:P3_PHASE -eq 'guard'
$state = "HKLM:\SOFTWARE\AeroP3\$dev"
$peer = $env:P3_PEER
$dns = $env:P3_DNS -split ' '
$nets = $env:P3_ROUTES -split ' '
$full = $env:P3_MODE -eq 'full'
$prefix = "$peer/32"
function Clear-AeroPNetwork {
    if ($guard) {
        $owned = Get-ItemProperty -LiteralPath $state -ErrorAction SilentlyContinue
        if ($owned.Owner -ne $tag) { return }
        if ($owned.NextHop) {
            Get-NetRoute -PolicyStore ActiveStore -InterfaceIndex $owned.Idx -DestinationPrefix $prefix -NextHop $owned.NextHop -ErrorAction SilentlyContinue |
                Where-Object RouteMetric -eq 3 | Remove-NetRoute -Confirm:$false
        }
        Get-NetFirewallRule -Group $tag -ErrorAction SilentlyContinue | Remove-NetFirewallRule
        Remove-Item -LiteralPath $state -Force
    } else {
        Get-DnsClientNrptRule | Where-Object Comment -eq $tag | ForEach-Object { Remove-DnsClientNrptRule -Name $_.Name -Force }
        Clear-DnsClientCache
        # Routes and interface-specific DNS disappear with the ephemeral Wintun adapter.
    }
}
if ($env:P3_ACTION -eq 'down') {
    Clear-AeroPNetwork
    exit 0
}
try {
    if ($guard) {
        if (Get-NetAdapter -Name $dev -IncludeHidden -ErrorAction SilentlyContinue) { throw "Adapter $dev exists" }
        if (Test-Path -LiteralPath $state) { throw "Existing VPN state at $state" }
        if (Get-NetFirewallProfile -PolicyStore ActiveStore | Where-Object { $_.Enabled -ne 'True' -or $_.AllowLocalFirewallRules -eq 'False' }) {
            throw 'All firewall profiles must allow local rules and be enabled'
        }
        $wan = Find-NetRoute -RemoteIPAddress $peer | Where-Object { $_.DestinationPrefix } | Select-Object -First 1
        if (!$wan) { throw 'No route to gateway' }
        $parent = Split-Path $state
        if (!(Test-Path -LiteralPath $parent)) { New-Item -Path $parent | Out-Null }
        New-Item -Path $state | Out-Null
        New-ItemProperty -Path $state -Name Owner -Value $tag | Out-Null
        if ($wan.DestinationPrefix -ne $prefix) {
            New-NetRoute -PolicyStore ActiveStore -InterfaceIndex $wan.InterfaceIndex -NextHop $wan.NextHop -DestinationPrefix $prefix -RouteMetric 3 | Out-Null
            New-ItemProperty -Path $state -Name Idx -Value $wan.InterfaceIndex -PropertyType DWord | Out-Null
            New-ItemProperty -Path $state -Name NextHop -Value $wan.NextHop | Out-Null
        }
        $local = $env:P3_OUTSIDE -split ' '
        $remote = if ($full) { $env:P3_PROTECT -split ' ' } else { $nets }
        $base = @{Group=$tag; Direction='Outbound'; Action='Block'; Profile='Any'; LocalAddress=$local}
        New-NetFirewallRule @base -DisplayName "$tag guard" -RemoteAddress $remote | Out-Null
        foreach ($protocol in 'TCP','UDP') {
            New-NetFirewallRule @base -DisplayName "$tag DNS $protocol" -Protocol $protocol -RemotePort 53,853 | Out-Null
        }
        $count = 3
        if ($full) {
            $port = [int]$env:P3_PORT
            $other = @()
            if ($port -gt 1) { $other += "1-$($port - 1)" }
            if ($port -lt 65535) { $other += "$($port + 1)-65535" }
            foreach ($protocol in 'TCP','UDP') {
                New-NetFirewallRule @base -DisplayName "$tag gateway $protocol" -Protocol $protocol -RemoteAddress $peer -RemotePort $other | Out-Null
            }
            $count += 2
        }
        if (@(Get-NetFirewallRule -PolicyStore ActiveStore -Group $tag).Count -ne $count) { throw 'Firewall policy not active' }
    } else {
        $adapter = Get-NetAdapter -Name $dev
        $index = $adapter.ifIndex
        Set-NetIPInterface -InterfaceIndex $index -InterfaceMetric 1 -PolicyStore ActiveStore
        if ($full) { $nets = '0.0.0.0/1','128.0.0.0/1','::/1','8000::/1' }
        foreach ($net in $nets) {
            $hop = if ($net.Contains(':')) { '::' } else { '0.0.0.0' }
            New-NetRoute -DestinationPrefix $net -InterfaceIndex $index -NextHop $hop -RouteMetric 1 -PolicyStore ActiveStore | Out-Null
        }
        Set-DnsClientServerAddress -InterfaceIndex $index -ServerAddresses $dns
        Add-DnsClientNrptRule -Namespace '.' -NameServers $dns -Comment $tag -DisplayName $tag
        Clear-DnsClientCache
        foreach ($ip in $dns) {
            $route = Find-NetRoute -RemoteIPAddress $ip | Where-Object { $_.DestinationPrefix }
            if ($route.InterfaceIndex -ne $index) { throw 'DNS route conflict' }
        }
    }
} catch {
    $reason = $_
    Clear-AeroPNetwork
    throw $reason
}
