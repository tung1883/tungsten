-- WezTerm dressed like Windows Terminal (dark, default settings).
local wezterm = require 'wezterm'
local act = wezterm.action
local config = wezterm.config_builder()

config.default_prog = { 'pwsh.exe', '-NoLogo' }
config.default_cwd = wezterm.home_dir .. '\\Documents\\work'
config.launch_menu = {
  { label = 'PowerShell', args = { 'pwsh.exe', '-NoLogo' } },
  { label = 'Windows PowerShell', args = { 'powershell.exe', '-NoLogo' } },
  { label = 'Command Prompt', args = { 'cmd.exe' } },
  { label = 'kali-linux', args = { 'wsl.exe', '-d', 'kali-linux' } },
}

-- Text
config.font = wezterm.font_with_fallback { 'Cascadia Mono', 'Segoe UI Emoji' }
config.font_size = 12.0
config.harfbuzz_features = { 'calt=0', 'liga=0' }
config.freetype_load_target = 'Light'
config.initial_cols = 120
config.initial_rows = 30
config.window_padding = { left = 8, right = 8, top = 8, bottom = 8 }
config.default_cursor_style = 'BlinkingBar'
config.cursor_thickness = '1px'
config.cursor_blink_ease_in = 'Constant'
config.cursor_blink_ease_out = 'Constant'
config.enable_scroll_bar = true
-- Ctrl +/- changes the text size only; the window stays as it is
config.adjust_window_size_when_changing_font_size = false
config.audible_bell = 'Disabled'

-- Campbell, the Windows Terminal default scheme
config.colors = {
  foreground = '#CCCCCC',
  background = '#0C0C0C',
  cursor_bg = '#FFFFFF',
  cursor_border = '#FFFFFF',
  cursor_fg = '#0C0C0C',
  selection_bg = '#FFFFFF',
  selection_fg = '#0C0C0C',
  scrollbar_thumb = '#555555',
  ansi = { '#0C0C0C', '#C50F1F', '#13A10E', '#C19C00', '#0037DA', '#881798', '#3A96DD', '#CCCCCC' },
  brights = { '#767676', '#E74856', '#16C60C', '#F9F1A5', '#3B78FF', '#B4009E', '#61D6D6', '#F2F2F2' },
  tab_bar = {
    active_tab = { bg_color = '#0C0C0C', fg_color = '#FFFFFF' },
    inactive_tab = { bg_color = '#2C2C2C', fg_color = '#C5C5C5' },
    inactive_tab_hover = { bg_color = '#383838', fg_color = '#FFFFFF' },
    new_tab = { bg_color = '#2C2C2C', fg_color = '#C5C5C5' },
    new_tab_hover = { bg_color = '#383838', fg_color = '#FFFFFF' },
    inactive_tab_edge = '#2C2C2C',
  },
}

-- Tabs in the title bar, with the Windows window buttons
config.window_decorations = 'INTEGRATED_BUTTONS|RESIZE'
config.integrated_title_button_style = 'Windows'
config.use_fancy_tab_bar = true
config.hide_tab_bar_if_only_one_tab = false
config.tab_max_width = 32
config.window_frame = {
  font = wezterm.font 'Segoe UI',
  font_size = 9.5,
  active_titlebar_bg = '#2C2C2C',
  inactive_titlebar_bg = '#2C2C2C',
}

-- A shell icon and a short name on each tab. The icons come with WezTerm's built-in symbol font.
local nf = wezterm.nerdfonts
local shells = {
  pwsh = { 'PowerShell', nf.md_powershell, '#3B8EEA' },
  powershell = { 'Windows PowerShell', nf.md_powershell, '#6CB6FF' },
  cmd = { 'Command Prompt', nf.cod_terminal_cmd, '#CCCCCC' },
  wsl = { 'kali-linux', nf.linux_kali_linux, '#4DA3FF' },
  wslhost = { 'kali-linux', nf.linux_kali_linux, '#4DA3FF' },
  bash = { 'Bash', nf.cod_terminal_bash, '#E8734A' },
}
wezterm.on('format-tab-title', function(tab)
  local panes = tab.panes or {} -- this tab's own panes, not the active tab's
  -- the icon follows the program in the pane; a name you set on the tab still wins
  local shown = tab.active_pane
  local process = (shown.foreground_process_name or ''):gsub('^.*[/\\]', ''):gsub('%.exe$', ''):lower()
  local title = shown.title:gsub('^.*[/\\]', ''):gsub('%.exe$', '')
  local shell = shells[process] or shells[title:lower()]
  if shell and shells[title:lower()] then title = shell[1] end
  if tab.tab_title and #tab.tab_title > 0 then title = tab.tab_title end
  if #title > 26 then title = wezterm.truncate_right(title, 25) .. '…' end
  -- a green dot: a long command finished in this tab
  local dot = ''
  for _, other in ipairs(panes) do
    local unseen = wezterm.GLOBAL.unseen
    if unseen and wezterm.json_parse(unseen)[tostring(other.pane_id)] then dot = '● ' end
  end
  return {
    -- the first colour here also paints the close button, so the icon comes first
    { Foreground = { Color = shell and shell[3] or '#CCCCCC' } },
    { Text = '  ' .. (shell and shell[2] or nf.cod_terminal) .. '  ' },
    { Foreground = { Color = '#16C60C' } },
    { Text = dot },
    { Foreground = { Color = tab.is_active and '#FFFFFF' or '#C5C5C5' } },
    { Text = title .. '  ' },
  }
end)


-- The keys and mouse of Windows Terminal
config.keys = {
  { key = 'n', mods = 'CTRL|SHIFT', action = act.SpawnWindow },
  { key = 'c', mods = 'CTRL', action = wezterm.action_callback(function(window, pane)
    if window:get_selection_text_for_pane(pane) ~= '' then
      window:perform_action(act.CopyTo 'Clipboard', pane)
      window:perform_action(act.ClearSelection, pane)
    else
      window:perform_action(act.SendKey { key = 'c', mods = 'CTRL' }, pane)
    end
  end) },
  { key = 'v', mods = 'CTRL', action = act.PasteFrom 'Clipboard' },
  { key = 'f', mods = 'CTRL|SHIFT', action = act.Search { CaseInSensitiveString = '' } },
  { key = 't', mods = 'CTRL|SHIFT', action = act.SpawnTab 'CurrentPaneDomain' },
  { key = 'w', mods = 'CTRL|SHIFT', action = act.CloseCurrentPane { confirm = true } },
  { key = 'd', mods = 'ALT|SHIFT', action = act.SplitHorizontal { domain = 'CurrentPaneDomain' } },
  { key = 'Space', mods = 'ALT|SHIFT', action = act.ShowLauncherArgs { flags = 'LAUNCH_MENU_ITEMS' } },
}
config.mouse_bindings = {
  { event = { Down = { streak = 1, button = 'Right' } }, mods = 'NONE', action = wezterm.action_callback(function(window, pane)
    if window:get_selection_text_for_pane(pane) ~= '' then
      window:perform_action(act.CopyTo 'Clipboard', pane)
      window:perform_action(act.ClearSelection, pane)
    else
      window:perform_action(act.PasteFrom 'Clipboard', pane)
    end
  end) },
}

-- Command jumping, copy last output, session contents, ask-the-agent and settings (Ctrl+,)
local extras = wezterm.home_dir .. '/.config/wezterm/extras.lua'
wezterm.add_to_config_reload_watch_list(extras)
dofile(extras).apply(config)

-- OpenGL flashes giant letters when a window opens on some Windows machines
config.front_end = 'WebGpu'

-- Settings for this machine only. install.ps1 never touches this file, which returns
-- a function: return function(config, wezterm) config.font_size = 13 end
local local_file = wezterm.home_dir .. '/.wezterm.local.lua'
local found = io.open(local_file)
if found then
  found:close()
  wezterm.add_to_config_reload_watch_list(local_file)
  dofile(local_file)(config, wezterm)
end

return config
