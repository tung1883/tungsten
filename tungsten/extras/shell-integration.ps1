# Invisible marks that tell WezTerm where each command and its output start (OSC 133),
# plus each command's result and run time. Your prompt looks the same.
# Dot-sourced from the PowerShell profile.
if ($Host.Name -eq 'ConsoleHost' -and -not $global:__wezMarks) {
    $global:__wezMarks = $true
    Import-Module PSReadLine -ErrorAction SilentlyContinue
    $global:__wezPrompt = $function:prompt
    $global:__wezLast = 0

    function global:prompt {
        $ok = $?
        $e = [char]27; $bel = [char]7
        $done = ''
        $last = Get-History -Count 1
        if ($last -and $last.Id -ne $global:__wezLast) {
            $global:__wezLast = $last.Id
            $ms = [long]($last.EndExecutionTime - $last.StartExecutionTime).TotalMilliseconds
            $first = ($last.CommandLine -split "`n")[0].Trim()
            $data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("$($last.Id)|$([int]$ok)|$ms|$first"))
            $done = "$e]133;D;$([int](-not $ok))$bel$e]1337;SetUserVar=wez_cmd=$data$bel"
        }
        # the folder, so that new panes, clicked paths and layout restore know where you are (OSC 7)
        $at = ''
        if ($PWD.Provider.Name -eq 'FileSystem' -and $PWD.ProviderPath -notlike '\\*') {
            $at = "$e]7;file://localhost/$([Uri]::EscapeUriString($PWD.ProviderPath.Replace('\', '/')).Replace('#', '%23').Replace('?', '%3F'))$bel"
        }
        $text = (& $global:__wezPrompt) -join ''
        "$done$at$e]133;A$bel$text$e]133;B$bel"
    }

    if (Get-Module PSReadLine) {
        # Plain grey suggestions: the default is italic, which draws in another font
        Set-PSReadLineOption -Colors @{ InlinePrediction = "$([char]27)[38;5;244m" } -ErrorAction SilentlyContinue
        function global:PSConsoleHostReadLine {
            $ok = $?
            $line = [Microsoft.PowerShell.PSConsoleReadLine]::ReadLine($Host.Runspace, $ExecutionContext, $ok)
            [Console]::Write("$([char]27)]133;C$([char]7)")
            $line
        }
    }
}
