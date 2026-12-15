# The session contents panel (Alt+T). Started by extras.lua, which passes the commands in environment variables.
# Each row is a link, so WezTerm handles the mouse; the keyboard is read here.
# Choosing a row only tells WezTerm which command to scroll to.
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$Host.UI.RawUI.WindowTitle = 'wez-toc'
$e = [char]27; $bel = [char]7
[Console]::Write("$e]2;wez-toc$bel")

$parts = @()
for ($i = 1; Test-Path "Env:WEZ_TOC_$i"; $i++) { $parts += (Get-Item "Env:WEZ_TOC_$i").Value; Remove-Item "Env:WEZ_TOC_$i" }
# one command per line, newest first: number, result (1, 0 or -), run time, text
$rows = @(($parts -join '') -split "`n" | Where-Object { $_ } | ForEach-Object {
    $f = $_ -split "`t", 4
    [pscustomobject]@{ Id = $f[0]; Ok = $f[1]; Time = $f[2]; Text = $f[3] -replace '[\x00-\x1F\x7F-\x9F]', ' ' }
})

$sel = 0; $top = 0; $seq = 0

function Show-Panel {
    $width = [Math]::Max([Console]::WindowWidth, 20)
    $height = [Math]::Max([Console]::WindowHeight - 3, 1)
    if ($script:sel -lt $script:top) { $script:top = $script:sel }
    if ($script:sel -ge $script:top + $height) { $script:top = $script:sel - $height + 1 }
    $out = "$e[?25l$e[H$e[2J`n $e[90mTHIS SESSION$e[0m`n"
    $last = [Math]::Min($script:top + $height, $rows.Count)
    for ($i = $script:top; $i -lt $last; $i++) {
        $r = $rows[$i]
        $mark, $colour = switch ($r.Ok) { '1' { '✓', '92' } '0' { '✗', '91' } default { '·', '90' } }
        $room = $width - $r.Time.Length - 6
        $text = if ($r.Text.Length -gt $room) { $r.Text.Substring(0, [Math]::Max($room - 1, 0)) + '…' } else { $r.Text.PadRight($room) }
        $back = if ($i -eq $script:sel) { "$e[48;2;38;52;77m" } else { '' }
        $link = "$e]8;;weztoc:$($r.Id)$bel"
        $out += "$back$link $e[${colour}m$mark$e[39m $text $e[90m$($r.Time) $e[0m$e]8;;$bel"
        if ($i -lt $last - 1) { $out += "`n" }
    }
    [Console]::Write($out)
}

Show-Panel
$size = [Console]::WindowWidth, [Console]::WindowHeight
while ($true) {
    if (-not [Console]::KeyAvailable) {
        Start-Sleep -Milliseconds 80
        $now = [Console]::WindowWidth, [Console]::WindowHeight
        if ($now[0] -ne $size[0] -or $now[1] -ne $size[1]) { $size = $now; Show-Panel }
        continue
    }
    $key = [Console]::ReadKey($true)
    if ($key.Key -eq 'Escape' -or $key.KeyChar -eq 'q') { break }
    if (($key.Key -eq 'UpArrow' -or $key.KeyChar -eq 'k') -and $sel -gt 0) { $sel--; Show-Panel }
    elseif (($key.Key -eq 'DownArrow' -or $key.KeyChar -eq 'j') -and $sel -lt $rows.Count - 1) { $sel++; Show-Panel }
    elseif ($key.Key -eq 'Enter' -and $rows.Count) {
        $seq++
        $data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("$($rows[$sel].Id)|$seq"))
        [Console]::Write("$e]1337;SetUserVar=wez_jump=$data$bel")
    }
}
