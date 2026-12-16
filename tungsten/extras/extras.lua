-- Extra features on top of .wezterm.lua: command jumping, copy last output, session contents,
-- ask-the-agent and a settings screen. Needs shell-integration.ps1 in the PowerShell profile.
local wezterm = require 'wezterm'
local act = wezterm.action
local M = {}

local dir = wezterm.home_dir .. '/.config/wezterm'
local settings_file = dir .. '/settings.json'

-- the features below the line need the forked build (tools/wezterm); stock WezTerm skips them
local fork = pcall(function() return act.ToggleScreenDraw end)

local defaults = {
  colon = true, gutter = true, status = true, marks = true, sticky = true, mask = false, smooth = true, menu = true,
  jump = true, copy = true, toc = true, ask = true, scrollbar = true, context = false,
  scheme = 'Campbell', font = 'Cascadia Mono', size = 12, shell = 'PowerShell', start = 'Documents\\work',
  agent = 'Claude', model = 'haiku', custom = '',
  proj = true, notify = true, link = true, tmux = false, persist = false, restore = false,
}
local choices = {
  scheme = { 'Campbell', 'OneHalfDark', 'Tokyo Night' },
  font = { 'Cascadia Mono', 'Cascadia Code', 'Consolas' },
  size = { 11, 12, 13, 14 },
  shell = { 'PowerShell', 'Windows PowerShell', 'Command Prompt' },
  start = { 'Documents\\work', 'Home' },
  agent = { 'Claude', 'Codex', 'Custom' },
  model = { 'haiku', 'sonnet', 'opus' },
}
local shell_args = {
  ['PowerShell'] = { 'pwsh.exe', '-NoLogo' },
  ['Windows PowerShell'] = { 'powershell.exe', '-NoLogo' },
  ['Command Prompt'] = { 'cmd.exe' },
}

local function load_settings()
  local s = {}
  for k, v in pairs(defaults) do s[k] = v end
  local f = io.open(settings_file, 'r')
  if f then
    local ok, saved = pcall(wezterm.json_parse, f:read('*a'))
    f:close()
    if ok and type(saved) == 'table' then
      for k, v in pairs(saved) do s[k] = v end
    end
  end
  return s
end

-- The settings file is watched, so writing it reloads the config. Only the
-- first write, which creates the file, has to ask.
local function save_settings(s)
  local old = io.open(settings_file, 'r')
  if old then old:close() end
  local f = io.open(settings_file, 'w')
  if f then f:write(wezterm.json_encode(s)); f:close() end
  if not old then wezterm.reload_configuration() end
end

-- ── commands of this session ────────────────────────────────────────────────

local function trim(text) return (text:gsub('^%s+', ''):gsub('%s+$', '')) end

-- Stock WezTerm leaves out the end row given to get_text_from_region; the
-- newer code the fork is built on includes it, up to and including end_x
local function region(pane, start_x, start_y, end_x, end_y)
  if fork then return pane:get_text_from_region(start_x, start_y, end_x, end_y) end
  return pane:get_text_from_region(start_x, start_y, 0, end_y + 1)
end

local function zone_text(pane, zone)
  return trim(region(pane, zone.start_x, zone.start_y, zone.end_x, zone.end_y))
end

-- every prompt with what was typed at it and, if it ran, its output
local function commands(pane)
  local list, prompts, current = {}, {}, nil
  for _, zone in ipairs(pane:get_semantic_zones()) do
    if zone.semantic_type == 'Prompt' then
      if #prompts == 0 or prompts[#prompts] ~= zone.start_y then prompts[#prompts + 1] = zone.start_y end
      current = nil
    elseif zone.semantic_type == 'Input' then
      local text = zone_text(pane, zone)
      if text ~= '' and #prompts > 0 then
        current = { prompt = #prompts, row = prompts[#prompts], text = text:match('^[^\n]*') }
        list[#list + 1] = current
      end
    elseif current and not current.output then
      current.output = zone
    end
  end
  return list, prompts
end

-- State that survives config reloads is kept as JSON text: the two WezTerm
-- versions hand stored tables back differently
local function get(name)
  local text = wezterm.GLOBAL[name]
  return text and wezterm.json_parse(text) or {}
end

local function set(name, value) wezterm.GLOBAL[name] = wezterm.json_encode(value) end

-- results sent by the shell, newest last
wezterm.on('user-var-changed', function(window, pane, name, value)
  if name ~= 'wez_cmd' then return end
  local _, ok, ms, text = value:match('^(%d+)|(%d)|(%d+)|(.*)$')
  if not ok then return end
  local all = get 'results'
  local key = tostring(pane:pane_id())
  local mine = {}
  for _, r in ipairs(all[key] or {}) do mine[#mine + 1] = r end
  mine[#mine + 1] = ok .. '|' .. ms .. '|' .. text
  while #mine > 200 do table.remove(mine, 1) end
  all[key] = mine
  set('results', all)

  -- a long command finished somewhere you are not looking
  if tonumber(ms) < 10000 or not load_settings().notify then return end
  local watching = window:is_focused() and window:active_pane():pane_id() == pane:pane_id()
  if watching then return end
  local unseen = {}
  for k, v in pairs(get 'unseen') do unseen[k] = v end
  unseen[key] = true
  set('unseen', unseen)
  local seconds = math.floor(tonumber(ms) / 1000)
  window:toast_notification(ok == '1' and 'Command finished' or 'Command failed',
    string.format('%s\n%dm %02ds', text:sub(1, 80), math.floor(seconds / 60), seconds % 60), nil, 6000)
end)

-- pair results with the commands on screen, from the newest backwards
local function add_results(pane, list)
  local results = get('results')[tostring(pane:pane_id())]
  if not results then return end
  local j = #results
  for i = #list, 1, -1 do
    for k = j, math.max(1, j - 5), -1 do
      local ok, ms, text = results[k]:match('^(%d)|(%d+)|(.*)$')
      if text == list[i].text then
        list[i].ok, list[i].ms, j = ok == '1', tonumber(ms), k - 1
        break
      end
    end
  end
end

local function duration(ms)
  if not ms then return '' end
  if ms < 60000 then return string.format('%.1fs', ms / 1000) end
  return string.format('%dm %02ds', math.floor(ms / 60000), math.floor(ms / 1000) % 60)
end

local function toast(window, message) window:toast_notification('WezTerm', message, nil, 2500) end

local function last_command(pane)
  local list = commands(pane)
  local last = list[#list]
  if not last then return nil end
  return last, last.output and zone_text(pane, last.output) or ''
end

local function copy_last(window, pane)
  local last, output = last_command(pane)
  if not last or output == '' then
    toast(window, last and 'The last command printed nothing' or 'No command marks yet: open a new tab')
    return
  end
  window:copy_to_clipboard(output, 'Clipboard')
  local _, breaks = output:gsub('\n', '')
  toast(window, 'Copied ' .. (breaks + 1) .. ' lines from: ' .. last.text)
end

-- ScrollToPrompt counts from the top line shown, so start from the very top
local function jump(window, pane, prompts, target)
  window:perform_action(act.ScrollToTop, pane)
  local steps = prompts[1] <= pane:get_dimensions().scrollback_top and target - 1 or target
  if steps > 0 then window:perform_action(act.ScrollToPrompt(steps), pane) end
end

local function jump_to(window, pane, target)
  local _, prompts = commands(pane)
  if target and prompts[target] then jump(window, pane, prompts, target) end
end

-- the panel open beside `pane`, if any
local function panel_of(pane)
  local tab = pane:tab()
  if not tab then return nil end
  for _, other in ipairs(tab:panes()) do
    if get('toc')[tostring(other:pane_id())] == pane:pane_id() then return other end
  end
end

local function close_pane(window, pane)
  pane:activate()
  window:perform_action(act.CloseCurrentPane { confirm = false }, pane)
end

local function contents(window, pane)
  if get('toc')[tostring(pane:pane_id())] then return close_pane(window, pane) end
  local open = panel_of(pane)
  if open then
    close_pane(window, open)
    return pane:activate()
  end
  local list = commands(pane)
  if #list == 0 then return toast(window, 'No commands yet. Marks start in tabs opened from now on.') end
  add_results(pane, list)
  -- handed over in environment variables, in pieces: one holds at most 32767 characters
  local env, chunk, size, count = {}, {}, 0, 0
  local function flush()
    if size > 0 then count = count + 1; env['WEZ_TOC_' .. count] = table.concat(chunk); chunk, size = {}, 0 end
  end
  for i = #list, math.max(1, #list - 199), -1 do
    local c = list[i]
    local text = c.text
    if #text > 200 then
      local cut = 200
      while text:byte(cut + 1) and text:byte(cut + 1) >= 128 and text:byte(cut + 1) < 192 do cut = cut - 1 end
      text = text:sub(1, cut)
    end
    local line = string.format('%d\t%s\t%s\t%s\n', c.prompt, c.ok == nil and '-' or (c.ok and '1' or '0'), duration(c.ms), text)
    if size + #line > 30000 then flush() end
    chunk[#chunk + 1] = line
    size = size + #line
  end
  flush()
  local panel = pane:split {
    direction = 'Right', size = 0.32,
    args = { 'pwsh.exe', '-NoLogo', '-NoProfile', '-File', dir .. '/toc.ps1' },
    set_environment_variables = env,
  }
  local owners = {}
  for k, v in pairs(get 'toc') do owners[k] = v end
  owners[tostring(panel:pane_id())] = pane:pane_id()
  set('toc', owners)
end

-- a row chosen in the panel, with the keyboard (user variable) or the mouse (link)
local function chosen(window, panel, target)
  local source = get('toc')[tostring(panel:pane_id())]
  local pane = source and wezterm.mux.get_pane(math.floor(source))
  if pane then jump_to(window, pane, tonumber(target)) end
end

wezterm.on('user-var-changed', function(window, pane, name, value)
  if name == 'wez_jump' then chosen(window, pane, value:match('^%d+')) end
end)

wezterm.on('open-uri', function(window, pane, uri)
  local target = uri:match('^weztoc:(%d+)$')
  if not target then return end
  chosen(window, pane, target)
  return false
end)

-- ── ask the agent ───────────────────────────────────────────────────────────

local function ask(window, pane)
  if pane:get_title() == 'wez-ask' then
    return window:perform_action(act.CloseCurrentPane { confirm = false }, pane)
  end
  local s = load_settings()
  local last, output = last_command(pane)
  local context = ''
  if last then
    -- the end of long output matters most; an environment variable also has a size limit
    if #output > 8000 then
      local from = #output - 8000
      while output:byte(from) and output:byte(from) >= 128 and output:byte(from) < 192 do from = from + 1 end
      output = '…' .. output:sub(from)
    end
    context = '$ ' .. last.text .. '\n' .. output
  end
  -- the context goes to the local script only; it decides whether the agent gets it
  pane:split {
    direction = 'Bottom', size = 0.4,
    args = { 'pwsh.exe', '-NoLogo', '-NoProfile', '-File', dir .. '/ask.ps1' },
    set_environment_variables = {
      WEZ_ASK_PANE = tostring(pane:pane_id()), WEZ_ASK_CONTEXT = context,
      WEZ_ASK_SEND = s.context and '1' or '0', WEZ_ASK_AGENT = s.agent, WEZ_ASK_MODEL = s.model,
      WEZ_ASK_CUSTOM = s.custom, WEZ_ASK_WEZTERM = wezterm.executable_dir .. '/wezterm.exe',
    },
  }
end

-- ── settings screen ─────────────────────────────────────────────────────────

local rows = {
  { 'jump', 'Jump between commands', 'Alt+Up / Alt+Down' },
  { 'copy', 'Copy last output', 'Alt+C' },
  { 'toc', 'Session contents', 'Alt+T' },
  { 'ask', 'Ask the agent', 'Alt+A' },
  { 'proj', 'Project switcher', 'Alt+P' },
  { 'notify', 'Done notifications', 'commands over 10s' },
  { 'link', 'Click file:line to open', 'Neovim, beside' },
  { 'tmux', 'tmux-style keys', 'Ctrl+B, then a key' },
  { 'persist', 'Keep shells after closing', 'turns off Alt+C, T, arrows; restart' },
  { 'restore', 'Restore layout on start', '' },
  { 'agent', 'Agent' },
  { 'model', 'Claude model' },
  { 'context', 'Send last output by default' },
  { 'scheme', 'Colour scheme' },
  { 'font', 'Font' },
  { 'size', 'Font size' },
  { 'scrollbar', 'Scrollbar' },
  { 'shell', 'Shell for new tabs' },
  { 'start', 'Start folder' },
}
if fork then
  for _, row in ipairs {
    { 'colon', ': on an empty prompt', 'opens the line command' },
    { 'gutter', 'Line numbers', 'Alt+N hides for now' },
    { 'status', 'Command result and time in gutter', '' },
    { 'marks', 'Command marks on scrollbar', '' },
    { 'sticky', 'Sticky command header', '' },
    { 'mask', 'Mask secrets', 'Alt+M' },
    { 'smooth', 'Smooth scrolling', '' },
    { 'menu', 'Shell list button by +', '' },
  } do rows[#rows + 1] = row end
end

local function show_settings(window, pane)
  local s = load_settings()
  local items = {}
  for _, row in ipairs(rows) do
    local id, name, key = row[1], row[2], row[3]
    local value = choices[id] and tostring(s[id]) or key or ''
    local box = choices[id] and ' › ' or (s[id] and '[x]' or '[ ]')
    items[#items + 1] = { id = id, label = box .. '  ' .. wezterm.pad_right(name, 30) .. value }
  end
  window:perform_action(act.InputSelector {
    title = 'Settings',
    description = 'Enter or click changes a setting, Esc closes. Saved in ~/.config/wezterm/settings.json',
    choices = items,
    action = wezterm.action_callback(function(win, p, id)
      if not id then return end
      local now = load_settings()
      if choices[id] then
        local at = 0
        for i, v in ipairs(choices[id]) do
          if v == now[id] then at = i end
        end
        now[id] = choices[id][at % #choices[id] + 1]
      else
        now[id] = not now[id]
      end
      save_settings(now)
      show_settings(win, p)
    end),
  }, pane)
end

-- ── folders ─────────────────────────────────────────────────────────────────

-- the folder of a pane as a Windows path, or nil
local function folder(pane)
  local url = pane:get_current_working_dir()
  if not url then return nil end
  local path
  if type(url) == 'userdata' then
    path = url.file_path
  else
    path = url:gsub('^file://[^/]*', ''):gsub('%%(%x%x)', function(h) return string.char(tonumber(h, 16)) end)
  end
  return path and (path:gsub('^/(%a:)', '%1'))
end

-- ── project switcher ────────────────────────────────────────────────────────

local function projects(window, pane)
  local root = wezterm.home_dir .. '/Documents/work'
  local items = {}
  local function scan(where, prefix)
    local ok, entries = pcall(wezterm.read_dir, where)
    if not ok then return end
    for _, path in ipairs(entries) do
      local name = path:match('[^/\\]+$')
      -- a folder is something that can be listed
      if name and not name:match('^%.') and pcall(wezterm.read_dir, path) then
        items[#items + 1] = { id = path, label = prefix .. name }
      end
    end
  end
  scan(root, '')
  scan(root .. '/tools', 'tools/')
  window:perform_action(act.InputSelector {
    title = 'Projects', fuzzy = true, choices = items,
    fuzzy_description = 'Type to find a project: ',
    action = wezterm.action_callback(function(win, p, id, label)
      if not id then return end
      win:perform_action(act.SwitchToWorkspace { name = label, spawn = { cwd = id } }, p)
    end),
  }, pane)
end

-- ── click file:line ─────────────────────────────────────────────────────────

local function is_file(path)
  local f = io.open(path, 'rb')
  if not f then return false end
  local readable = f:read(0) ~= nil
  f:close()
  return readable
end

wezterm.on('open-uri', function(window, pane, uri)
  local path, line = uri:match('^wezfile:(.*):(%d+)$')
  if not path then return end
  -- network paths are refused: merely opening one sends your Windows sign-in to that server
  if path:match('^[\\/][\\/]') then return false end
  if not (path:match('^%a:') or path:match('^[\\/]')) then
    local base = folder(pane)
    if not base then return false end
    path = base:gsub('[\\/]$', '') .. '/' .. path
  end
  if is_file(path) then
    pane:split { direction = 'Right', size = 0.5, args = { 'nvim', '+' .. line, '--', path } }
  else
    window:toast_notification('WezTerm', 'No such file: ' .. path, nil, 2500)
  end
  return false
end)

-- ── layout restore ──────────────────────────────────────────────────────────

local layout_file = dir .. '/layout.json'

local function read_layout()
  local f = io.open(layout_file, 'r')
  if not f then return nil end
  local ok, saved = pcall(wezterm.json_parse, f:read('*a'))
  f:close()
  return ok and type(saved) == 'table' and saved or nil
end

local function save_layout()
  local windows, known = {}, false
  for _, win in ipairs(wezterm.mux.all_windows()) do
    local tabs = {}
    for _, tab in ipairs(win:tabs()) do
      local panes = {}
      for _, info in ipairs(tab:panes_with_info()) do
        local title = info.pane:get_title()
        if title ~= 'wez-ask' and title ~= 'wez-output' and title ~= 'wez-toc' then
          panes[#panes + 1] = { left = info.left, top = info.top, width = info.width, height = info.height, cwd = folder(info.pane) }
          known = known or panes[#panes].cwd ~= nil
        end
      end
      if #panes > 0 then tabs[#tabs + 1] = panes end
    end
    if #tabs > 0 then windows[#windows + 1] = { workspace = win:get_workspace(), tabs = tabs } end
  end
  -- the window shown while connecting to the background server has no folder: it must not replace a real layout
  if #windows == 0 or not known then return end
  local f = io.open(layout_file, 'w')
  if f then f:write(wezterm.json_encode { saved = os.time(), windows = windows }); f:close() end
end

-- split `pane`, which covers `rects`, along a line that no rectangle crosses
local function rebuild(pane, rects)
  if #rects < 2 then return end
  for _, axis in ipairs { { 'left', 'width', 'Right' }, { 'top', 'height', 'Bottom' } } do
    local at, size = axis[1], axis[2]
    for _, cut in ipairs(rects) do
      local first, second, crosses, from, to = {}, {}, false, math.huge, 0
      for _, r in ipairs(rects) do
        from, to = math.min(from, r[at]), math.max(to, r[at] + r[size])
        if r[at] + r[size] <= cut[at] then first[#first + 1] = r
        elseif r[at] >= cut[at] then second[#second + 1] = r
        else crosses = true end
      end
      if not crosses and #first > 0 and #second > 0 then
        local other = pane:split { direction = axis[3], size = (to - cut[at]) / (to - from), cwd = second[1].cwd }
        rebuild(pane, first)
        rebuild(other, second)
        return
      end
    end
  end
end

local function top_left(rects)
  local best = rects[1]
  for _, r in ipairs(rects) do
    if r.top + r.left < best.top + best.left then best = r end
  end
  return best
end

local function restore_layout(fresh_server)
  local saved = read_layout()
  if not saved then return false end
  -- saved a moment ago means another WezTerm is still running: do not open everything twice
  if not fresh_server and os.time() - (saved.saved or 0) < 6 then return false end
  local made = false
  for _, w in ipairs(saved.windows or {}) do
    local window
    for _, rects in ipairs(w.tabs) do
      local first = top_left(rects)
      local pane
      if window then
        local _, p = window:spawn_tab { cwd = first.cwd }
        pane = p
      else
        local _, p, win = wezterm.mux.spawn_window { cwd = first.cwd, workspace = w.workspace }
        window, pane, made = win, p, true
      end
      rebuild(pane, rects)
    end
  end
  return made
end

-- ── apply ───────────────────────────────────────────────────────────────────

-- keys pass through to full-screen programs such as Neovim
local function bind(key, mods, fn)
  return { key = key, mods = mods, action = wezterm.action_callback(function(window, pane)
    -- in copy mode `pane` is the overlay; the commands belong to the pane under
    -- it, which has the same id
    pane = wezterm.mux.get_pane(pane:pane_id()) or pane
    if pane:is_alt_screen_active() and not pane:get_title():match('^wez%-') then
      window:perform_action(act.SendKey { key = key, mods = mods }, pane)
    else
      fn(window, pane)
    end
  end) }
end

-- Alt keys that full-screen programs such as Neovim use must reach them
local function keep_for_programs(key, mods, action)
  return bind(key, mods, function(window, pane)
    window:perform_action(action, pane)
  end)
end

function M.apply(config)
  local s = load_settings()
  wezterm.add_to_config_reload_watch_list(settings_file)

  config.font = wezterm.font_with_fallback { s.font, 'Segoe UI Emoji' }
  config.font_size = s.size
  config.enable_scroll_bar = s.scrollbar
  config.default_prog = shell_args[s.shell] or config.default_prog
  config.default_cwd = s.start == 'Home' and wezterm.home_dir or wezterm.home_dir .. '\\Documents\\work'

  local scheme = s.scheme ~= 'Campbell' and wezterm.color.get_builtin_schemes()[s.scheme]
  if scheme then
    -- copied into config.colors, which the Ctrl+Shift+S viewer also reads
    for _, k in ipairs { 'foreground', 'background', 'cursor_bg', 'cursor_border', 'cursor_fg', 'selection_bg', 'selection_fg', 'ansi', 'brights' } do
      config.colors[k] = scheme[k] or config.colors[k]
    end
    config.colors.tab_bar.active_tab.bg_color = config.colors.background
  end

  local keys = config.keys or {}
  local function add(key) keys[#keys + 1] = key end
  if fork then
    -- WezTerm releases are not updates for this build
    config.check_for_updates = false
    config.line_number_gutter = s.gutter
    config.gutter_command_status = s.status
    config.scrollbar_command_marks = s.marks
    config.sticky_command_header = s.sticky
    config.mask_secrets = s.mask
    config.smooth_scrolling = s.smooth
    config.show_launch_menu_button = s.menu
    local function flip(name)
      return wezterm.action_callback(function()
        local now = load_settings()
        now[name] = not now[name]
        save_settings(now)
      end)
    end
    -- the whole left column; the key built into the fork is instant, no config reload
    local ok, toggle = pcall(function() return act.ToggleLineGutter end)
    if ok then add(keep_for_programs('n', 'ALT', toggle)) end
    local has_mask, mask = pcall(function() return act.ToggleSecretMask end)
    add(keep_for_programs('m', 'ALT', has_mask and mask or flip 'mask'))
    add(keep_for_programs('k', 'ALT', act.TogglePinSelection))
    add { key = 'd', mods = 'ALT', action = act.ToggleScreenDraw }
    add { key = 'a', mods = 'CTRL|SHIFT', action = act.ToggleScreenDraw }
  end
  -- WezTerm reports no command marks for shells held by the background server
  local function marked(fn)
    return function(window, pane)
      if pane:get_domain_name() == 'unix' then
        toast(window, 'Not available while "Keep shells after closing" is on (Ctrl+,)')
      else
        fn(window, pane)
      end
    end
  end
  if s.jump then
    add(bind('UpArrow', 'ALT', marked(function(w, p) w:perform_action(act.ScrollToPrompt(-1), p) end)))
    add(bind('DownArrow', 'ALT', marked(function(w, p) w:perform_action(act.ScrollToPrompt(1), p) end)))
  end
  if s.copy then add(bind('c', 'ALT', marked(copy_last))) end
  add(keep_for_programs('v', 'ALT', act.ActivateCopyMode))
  -- in copy mode: Shift+arrows select, Ctrl+C copies like y
  local has_select, start = pcall(function() return act.CopyMode 'StartSelection' end)
  if has_select and wezterm.gui then
    local tables = config.key_tables or {}
    local copy_mode = tables.copy_mode or wezterm.gui.default_key_tables().copy_mode
    local function extend(key, mods, move)
      copy_mode[#copy_mode + 1] = { key = key, mods = mods, action = act.Multiple { start, act.CopyMode(move) } }
    end
    extend('LeftArrow', 'SHIFT', 'MoveLeft')
    extend('RightArrow', 'SHIFT', 'MoveRight')
    extend('UpArrow', 'SHIFT', 'MoveUp')
    extend('DownArrow', 'SHIFT', 'MoveDown')
    extend('LeftArrow', 'CTRL|SHIFT', 'MoveBackwardWord')
    extend('RightArrow', 'CTRL|SHIFT', 'MoveForwardWord')
    extend('Home', 'SHIFT', 'MoveToStartOfLine')
    extend('End', 'SHIFT', 'MoveToEndOfLineContent')
    copy_mode[#copy_mode + 1] = { key = 'c', mods = 'CTRL', action = act.Multiple {
      act.CopyTo 'ClipboardAndPrimarySelection', act.ScrollToBottom, act.CopyMode 'Close' } }
    -- assigned whole: a table read back from the config is a copy
    tables.copy_mode = copy_mode
    config.key_tables = tables
  end
  -- the vim style ":" line of the fork
  local has_line, command_line = pcall(function() return act.ToggleCommandLine end)
  if has_line then
    -- an unknown field is an error, so only on a build that has it
    pcall(function() config.colon_opens_command_line = s.colon end)
    add(keep_for_programs('g', 'ALT', command_line))
    add(keep_for_programs(';', 'ALT', command_line))
  end
  if s.toc then add(bind('t', 'ALT', marked(contents))) end
  if s.ask then add(bind('a', 'ALT', ask)) end
  if s.proj then add(bind('p', 'ALT', projects)) end

  if s.link then
    local rules = config.hyperlink_rules or wezterm.default_hyperlink_rules()
    rules[#rules + 1] = {
      regex = [[(?<![\w:/\\.-])((?:[A-Za-z]:[\\/])?(?:[\w.~-]+[\\/])*[\w-][\w.-]*\.[A-Za-z]\w{0,7}):(\d+)(?::\d+)?]],
      format = 'wezfile:$1:$2',
    }
    config.hyperlink_rules = rules
  end

  if s.tmux then
    config.leader = { key = 'b', mods = 'CTRL', timeout_milliseconds = 1500 }
    local function leader(key, action, mods) add { key = key, mods = mods or 'LEADER', action = action } end
    leader('%', act.SplitHorizontal { domain = 'CurrentPaneDomain' }, 'LEADER|SHIFT')
    leader('"', act.SplitVertical { domain = 'CurrentPaneDomain' }, 'LEADER|SHIFT')
    leader('c', act.SpawnTab 'CurrentPaneDomain')
    leader('n', act.ActivateTabRelative(1))
    leader('p', act.ActivateTabRelative(-1))
    leader('x', act.CloseCurrentPane { confirm = true })
    leader('z', act.TogglePaneZoomState)
    leader('o', act.ActivatePaneDirection 'Next')
    leader('s', act.ShowLauncherArgs { flags = 'WORKSPACES' })
    for _, d in ipairs { 'Left', 'Right', 'Up', 'Down' } do leader(d .. 'Arrow', act.ActivatePaneDirection(d)) end
    for i = 1, 9 do leader(tostring(i), act.ActivateTab(i - 1)) end
    leader('b', act.SendKey { key = 'b', mods = 'CTRL' }, 'LEADER|CTRL')
  end

  if s.persist then
    config.unix_domains = { { name = 'unix' } }
    config.default_gui_startup_args = { 'connect', 'unix' }
  end
  add { key = ',', mods = 'CTRL', action = wezterm.action_callback(show_settings) }
  config.keys = keys
end

-- save the layout every few seconds, and clear a tab's finished mark once it is looked at
wezterm.on('update-status', function(window, pane)
  local unseen = get 'unseen'
  local key = tostring(pane:pane_id())
  if unseen and unseen[key] and window:is_focused() then
    local rest = {}
    for k, v in pairs(unseen) do if k ~= key then rest[k] = v end end
    set('unseen', rest)
  end
  if os.time() - (wezterm.GLOBAL.layout_at or 0) >= 3 and load_settings().restore then
    wezterm.GLOBAL.layout_at = os.time()
    save_layout()
  end
end)

-- a normal start, and the start of the background server when shells are kept
wezterm.on('gui-startup', function(cmd)
  if not (cmd and cmd.args) and load_settings().restore and restore_layout() then return end
  if cmd then wezterm.mux.spawn_window(cmd) end
end)
wezterm.on('mux-startup', function()
  -- a server that is only now starting holds no shells yet, so there is nothing to double
  if load_settings().restore then restore_layout(true) end
end)

M.projects, M.folder, M.save_layout = projects, folder, save_layout

-- for tests
M.jump_to, M.jump, M.commands, M.copy_last, M.contents, M.ask, M.show_settings = jump_to, jump, commands, copy_last, contents, ask, show_settings

return M
