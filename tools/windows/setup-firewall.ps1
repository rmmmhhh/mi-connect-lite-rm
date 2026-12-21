# Windows PowerShell 5.1. The installer embeds this same interactive tool.
[CmdletBinding()]
param([string]$Client)

$ErrorActionPreference = 'Stop'
$groupName = 'MiConnectLite.LanReceive.v1'
$title = 'MiConnectLite · 局域网接收'

function Get-LanScope([string]$Address, [int]$Prefix) {
    # Only directly connected RFC1918 subnets, never a default route or public range.
    $min = 33
    if ($Address -match '^10\.') { $min = 8 }
    elseif ($Address -match '^172\.(1[6-9]|2[0-9]|3[01])\.') { $min = 12 }
    elseif ($Address -match '^192\.168\.') { $min = 16 }
    if ($Prefix -lt $min -or $Prefix -gt 30) { return }
    $bytes = ([ipaddress]$Address).GetAddressBytes()
    for ($i=0; $i -lt 4; $i++) {
        $bits = [Math]::Max(0, [Math]::Min(8, $Prefix-8*$i))
        $bytes[$i] = $bytes[$i] -band (255 -shl (8-$bits))
    }
    return "$($bytes -join '.')/$Prefix"
}

function Get-LanChoices {
    foreach ($net in Get-NetConnectionProfile) {
        if ($net.NetworkCategory -notin 'Private','Public') { continue }
        $nic = Get-NetAdapter -InterfaceIndex $net.InterfaceIndex -ErrorAction SilentlyContinue
        if (!$nic -or $nic.Status -ne 'Up' -or $nic.InterfaceType -notin 6,71) { continue }
        if ($net.InterfaceAlias -match '[*?\[\]]') { continue }
        foreach ($ip in Get-NetIPAddress -InterfaceIndex $net.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue) {
            if ($ip.AddressState -ne 'Preferred' -or $ip.SkipAsSource) { continue }
            $range = Get-LanScope $ip.IPAddress $ip.PrefixLength
            if (!$range) { continue }
            $type = if ($net.NetworkCategory -eq 'Public') { '公用' } else { '专用' }
            [pscustomobject]@{
                Alias = $net.InterfaceAlias
                Profile = [string]$net.NetworkCategory
                Range = $range
                Label = "$($net.InterfaceAlias)  ·  $($net.Name)  ·  $type  ·  $range"
            }
        }
    }
}

function Get-AppRules([string]$Store) {
    # Avoid matching paths via wildcard patterns, especially in user profile names.
    Get-NetFirewallApplicationFilter -PolicyStore $Store |
        Where-Object { $_.Program -eq $Client } |
        Get-NetFirewallRule | Where-Object { $_.Direction -eq 'Inbound' }
}

function Test-PromptBlock($Rule, [string]$Profile) {
    if ($Rule.Profile -ne $Profile -or $Rule.Action -ne 'Block' -or
        $Rule.PolicyStoreSourceType -ne 'Local' -or $Rule.Group -or
        $Rule.Name -notmatch ('^(TCP|UDP) Query User\{[0-9a-f-]{36}\}'+[regex]::Escape($Client)+'$')) { return $false }
    $port = $Rule | Get-NetFirewallPortFilter
    $addr = $Rule | Get-NetFirewallAddressFilter
    return ($port.Protocol -in 'TCP','UDP' -and $port.LocalPort -eq 'Any' -and
        $port.RemotePort -eq 'Any' -and $addr.LocalAddress -eq 'Any' -and
        $addr.RemoteAddress -eq 'Any' -and ($Rule | Get-NetFirewallInterfaceFilter).InterfaceAlias -eq 'Any')
}

function Set-LanAccess($Choice) {
    $fresh = @(Get-LanChoices | Where-Object { $_.Label -eq $Choice.Label })
    if ($fresh.Count -ne 1) { throw '网络已改变，请重新打开修复工具。' }
    $policy = Get-NetFirewallProfile -Name $Choice.Profile -PolicyStore ActiveStore
    if ($policy.AllowLocalFirewallRules -eq 'False' -or $policy.AllowInboundRules -eq 'False') {
        throw '系统策略禁止本地入站例外，请联系网络管理员。'
    }
    $active = @(Get-AppRules ActiveStore)
    $blocks = @($active | Where-Object {
        $_.Enabled -eq 'True' -and $_.Action -eq 'Block' -and
        ([string]$_.Profile -eq 'Any' -or ([string]$_.Profile -split ', ') -contains $Choice.Profile)
    })
    foreach ($b in $blocks) {
        if (!(Test-PromptBlock $b $Choice.Profile)) { throw '检测到其他阻止规则，已保留。请联系管理员检查。' }
    }
    $local = @(Get-AppRules PersistentStore)
    $ours = @($local | Where-Object { $_.Group -eq $groupName -and $_.Profile -eq $Choice.Profile })
    $restoreIds = @($blocks | ForEach-Object { $_.Name.Split('{')[1].Split('}')[0] })
    foreach ($old in $ours) {
        $restoreIds += @($old.Description -split ',' | Where-Object { $_ -match '^[0-9a-f-]{36}$' })
    }
    $receipt = (@($restoreIds | Sort-Object -Unique) -join ',')
    $created = @()
    $disabled = @()
    try {
        foreach ($proto in 'TCP','UDP') {
            $id = 'MCL-LAN-'+[guid]::NewGuid().ToString('N')
            $spec = @{
                Name=$id; Group=$groupName; DisplayName="MiConnectLite - $($Choice.Alias) $($Choice.Range) ($proto)"
                Program=$Client; Direction='Inbound'; Action='Allow'; Profile=$Choice.Profile
                Protocol=$proto; Enabled='True'; InterfaceAlias=$Choice.Alias
                RemoteAddress=$Choice.Range; EdgeTraversalPolicy='Block'; PolicyStore='PersistentStore'
            }
            if ($receipt) { $spec.Description=$receipt }
            New-NetFirewallRule @spec | Out-Null
            $created += $id
        }
        foreach ($b in $blocks) {
            $match = @($local | Where-Object { $_.Name -eq $b.Name -and $_.Enabled -eq 'True' })
            if ($match.Count -ne 1) { throw '无法匹配本机阻止规则。' }
            $match[0] | Disable-NetFirewallRule
            $disabled += $match[0]
        }
        $effective = @(Get-AppRules ActiveStore)
        foreach ($id in $created) {
            $ok = @($effective | Where-Object {
                $_.Name -eq $id -and $_.Enabled -eq 'True' -and $_.Action -eq 'Allow' -and $_.Profile -eq $Choice.Profile
            })
            if ($ok.Count -ne 1) { throw '未检测到生效的防火墙规则。' }
        }
        if ($effective | Where-Object { $_.Name -in $blocks.Name -and $_.Enabled -eq 'True' }) {
            throw '系统仍在阻止接收。'
        }
        foreach ($old in $ours) { $old | Remove-NetFirewallRule }
    } catch {
        foreach ($rule in $disabled) { $rule | Enable-NetFirewallRule -ErrorAction Continue }
        foreach ($id in $created) { Remove-NetFirewallRule -Name $id -ErrorAction Continue }
        throw
    }
}

function Undo-LanAccess {
    $local = @(Get-AppRules PersistentStore)
    $ours = @($local | Where-Object { $_.Group -eq $groupName })
    foreach ($own in $ours) {
        foreach ($b in $local) {
            if ($b.Enabled -eq 'False' -and (Test-PromptBlock $b ([string]$own.Profile)) -and
                $b.Name.Split('{')[1].Split('}')[0] -in ($own.Description -split ',')) {
                $b | Enable-NetFirewallRule
            }
        }
    }
    foreach ($rule in $ours) { $rule | Remove-NetFirewallRule }
}

function Show-LanDialog {
    $form = New-Object Windows.Forms.Form
    $form.Text = $title
    $form.Font = New-Object Drawing.Font('Microsoft YaHei UI',10)
    $form.ClientSize = New-Object Drawing.Size(560,285)
    $form.StartPosition = 'CenterScreen'
    $form.FormBorderStyle = 'FixedDialog'
    $form.MaximizeBox = $false
    $form.AutoScaleMode = 'Dpi'
    $label = New-Object Windows.Forms.Label
    $label.SetBounds(20,16,520,66)
    $label.Text = "请选择手机所在的可信网络。仅允许此程序在所选网卡和 IPv4 网段接收 TCP / UDP 连接。不会关闭防火墙或更改网络类别。"
    $list = New-Object Windows.Forms.ComboBox
    $list.SetBounds(20,84,520,32)
    $list.DropDownStyle = 'DropDownList'
    $nets = @(Get-LanChoices)
    foreach ($net in $nets) { [void]$list.Items.Add($net.Label) }
    if ($nets.Count -eq 1) { $list.SelectedIndex=0 }
    $note = New-Object Windows.Forms.Label
    $note.SetBounds(20,124,520,98)
    $note.Text = "将停用该程序在此网络类别下由 Windows 弹窗生成的阻止规则。相同网卡和网段的其他网络也可能匹配，请勿在公共热点上使用。`n$Client"
    if (!$nets.Count) { $note.Text='未找到适用的局域网。请连接家庭 Wi-Fi 或有线网络后重试。' }
    $apply = New-Object Windows.Forms.Button
    $apply.SetBounds(289,230,120,38)
    $apply.Text = '允许接收'
    $apply.Enabled = ($list.SelectedIndex -ge 0)
    $list.add_SelectedIndexChanged({ $apply.Enabled = ($list.SelectedIndex -ge 0) })
    $apply.DialogResult = 'OK'
    $undo = New-Object Windows.Forms.Button
    $undo.SetBounds(20,230,164,38)
    $undo.Text = '撤销本工具的设置'
    $undo.DialogResult = 'Retry'
    $cancel = New-Object Windows.Forms.Button
    $cancel.SetBounds(422,230,118,38)
    $cancel.Text = '取消'
    $cancel.DialogResult = 'Cancel'
    $form.CancelButton = $cancel
    $form.Controls.AddRange(@($label,$list,$note,$apply,$undo,$cancel))
    try {
        $result = $form.ShowDialog()
        if ($result -eq 'OK') {
            $choice=$nets[$list.SelectedIndex]
            Set-LanAccess $choice
            return "已配置并核对入站规则。请从手机发送小文件验证接收。`n$($choice.Label)"
        }
        if ($result -eq 'Retry') {
            Undo-LanAccess
            return '已撤销本工具为该程序配置的入站规则。'
        }
    } finally { $form.Dispose() }
}

if ($MyInvocation.InvocationName -eq '.') { return }
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
[Windows.Forms.Application]::EnableVisualStyles()
try {
    if (!$Client) { $Client = Join-Path $env:LOCALAPPDATA 'Programs\MiConnectLite\MiConnectLite.exe' }
    if (!(Test-Path -LiteralPath $Client -PathType Leaf) -or [IO.Path]::GetFileName($Client) -ne 'MiConnectLite.exe' -or
        $Client -notmatch '^[A-Za-z]:\\' -or $Client.Contains('%')) { throw '未找到本地 MiConnectLite 主程序，请先安装或完整解压。' }
    $Client = (Get-Item -LiteralPath $Client).FullName
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw '修改防火墙需要管理员权限。' }
    $message=Show-LanDialog
    if ($message) { [void][Windows.Forms.MessageBox]::Show([string]$message,$title) }
} catch {
    [void][Windows.Forms.MessageBox]::Show($_.Exception.Message,$title,'OK','Warning')
    exit 1
}
