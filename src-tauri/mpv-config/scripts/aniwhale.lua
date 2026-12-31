-- aniwhale.lua — AniWhale's control bar (OSC), drawn by mpv inside the app's window.
--
-- Icons use vector shapes so the bar needs no icon font. The mini player
-- shows only play/pause and progress.
--
-- The app is the source of truth for everything that is not mpv's own. It
-- sends its state with `script-message-to aniwhale aniwhale-state <json>`
-- (the episodes of the work, which one plays, the next one, the danmaku,
-- their style, the upscale choice); this script asks it to act with
-- `script-message aniwhale-...`, which the app reads over mpv's JSON IPC as
-- a client-message: the next episode, play an episode, toggle the danmaku,
-- change one danmaku style value, remember the upscale choice, go to the
-- small window. Pause, seeking, speed, full screen and the Anime4K shaders
-- are mpv's own and are set here directly.
--
-- Messages understood (script-message-to aniwhale …):
--   aniwhale-state <json>       the app's state (see `apply_state`)
--   aniwhale-show [seconds]     show the bar now (tests, screenshots)
--   aniwhale-menu <kind>        open a menu: speed | episodes | danmaku | upscale | sub | audio
-- Messages sent (script-message …, read by the app):
--   aniwhale-ready              repeated every second until a state arrives
--   aniwhale-next               play the next episode
--   aniwhale-play-episode <n>   play episode n of the same work
--   aniwhale-danmaku-toggle     show / hide the danmaku of this video
--   aniwhale-danmaku-style <key> <value>   opacity | font_size | scroll_secs | area
--   aniwhale-upscale <mode>     off | standard | high (applied here, remembered by the app)
--   aniwhale-mini               the small window (the app's corner box)

local mp = require "mp"
local msg = require "mp.msg"
local utils = require "mp.utils"

-- ------------------------------------------------------------------ options

local opts = {
    font = "Microsoft JhengHei",
    -- seconds the mouse may rest before the bar hides (while playing)
    hide_after = 2.5,
    -- the bar is the small one below this window width (logical pixels)
    mini_below = 600,
    -- colours as RRGGBB
    accent = "34D399",
    panel_alpha = 0x48, -- 0 opaque … 255 transparent
}
require("mp.options").read_options(opts, "aniwhale")

local SPEEDS = { 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0 }

-- Anime4K (MIT, shaders/anime4k): mode A "fast" and mode A "HQ" of the
-- upstream presets. `off` clears the shader list.
local UPSCALE = {
    { id = "off", label = "關", hint = "原始畫面" },
    { id = "standard", label = "標準", hint = "Anime4K 快速（A 模式）" },
    { id = "high", label = "高品質", hint = "Anime4K 高品質（A 模式 HQ），較吃顯示卡" },
}
local SHADERS = {
    standard = { "Anime4K_Clamp_Highlights", "Anime4K_Restore_CNN_M", "Anime4K_Upscale_CNN_x2_M", "Anime4K_AutoDownscalePre_x2", "Anime4K_AutoDownscalePre_x4", "Anime4K_Upscale_CNN_x2_S" },
    high = { "Anime4K_Clamp_Highlights", "Anime4K_Restore_CNN_VL", "Anime4K_Upscale_CNN_x2_VL", "Anime4K_AutoDownscalePre_x2", "Anime4K_AutoDownscalePre_x4", "Anime4K_Upscale_CNN_x2_M" },
}

-- the danmaku style values offered (the same setting the app's 設定 page edits)
local STYLE_CHOICES = {
    { key = "opacity", label = "不透明度", values = { 0.3, 0.5, 0.7, 0.8, 1.0 }, show = function(v) return string.format("%d%%", math.floor(v * 100 + 0.5)) end },
    { key = "font_size", label = "字體大小", values = { 32, 40, 48, 56, 64 }, show = function(v) return tostring(math.floor(v + 0.5)) end },
    { key = "scroll_secs", label = "捲動速度", values = { 12, 10, 8, 6, 4 }, show = function(v) return string.format("%d 秒過場", math.floor(v + 0.5)) end },
    { key = "area", label = "顯示區域", values = { 0.25, 0.5, 0.75, 1.0 }, show = function(v) return string.format("上 %d%%", math.floor(v * 100 + 0.5)) end },
}

-- ------------------------------------------------------------------ state

local state = {
    osd_w = 0,
    osd_h = 0,
    scale = 1,
    mouse = { x = -1, y = -1 },
    mouse_in = false,
    last_move = mp.get_time(),
    visible = false,
    pause = false,
    time_pos = 0,
    duration = 0,
    speed = 1,
    fullscreen = false,
    ranges = {},
    dragging = false,
    hover = nil, -- id of the hovered button / "progress"
    menu = nil, -- the open menu, see open_menu
    buttons = {}, -- hit boxes of the last render
    progress = nil, -- hit box of the progress line
    -- the app's state (aniwhale-state); nothing is known until it arrives
    app = nil,
    ready_timer = nil,
    render_asked = false,
    show_until = 0,
    applied_upscale = nil,
}

local function clamp(v, lo, hi)
    if v < lo then return lo end
    if v > hi then return hi end
    return v
end

local function fmt_time(t)
    if not t or t ~= t or t < 0 then t = 0 end
    t = math.floor(t + 0.5)
    local h, m, s = math.floor(t / 3600), math.floor(t / 60) % 60, t % 60
    if h > 0 then return string.format("%d:%02d:%02d", h, m, s) end
    return string.format("%02d:%02d", m, s)
end

-- text safe inside an ASS event
local function esc(s)
    s = tostring(s or "")
    s = s:gsub("\\", "\\\xe2\x80\x8b"):gsub("{", "\\{"):gsub("}", "\\}"):gsub("\n", " ")
    return s
end

-- RRGGBB → ASS &HBBGGRR&
local function col(rgb)
    return "&H" .. rgb:sub(5, 6) .. rgb:sub(3, 4) .. rgb:sub(1, 2) .. "&"
end

local function alpha(a)
    return string.format("&H%02X&", clamp(math.floor(a + 0.5), 0, 255))
end

-- the first `n` characters
local function utf8_cut(s, n)
    local out, i = {}, 0
    for c in s:gmatch("[%z\1-\127\194-\244][\128-\191]*") do
        i = i + 1
        if i > n then return table.concat(out) .. "…" end
        out[i] = c
    end
    return s
end

-- ------------------------------------------------------------------ talking to the app

local function tell(...)
    mp.commandv("script-message", ...)
end

local function ask_ready()
    tell("aniwhale-ready")
end

local function request_render()
    if state.render_asked then return end
    state.render_asked = true
    mp.add_timeout(0.016, function()
        state.render_asked = false
        state.render()
    end)
end

-- ------------------------------------------------------------------ the shaders (Anime4K)

local function apply_upscale(mode)
    if mode ~= "standard" and mode ~= "high" then mode = "off" end
    if state.applied_upscale == mode then return end
    state.applied_upscale = mode
    mp.commandv("change-list", "glsl-shaders", "clr", "")
    for _, name in ipairs(SHADERS[mode] or {}) do
        local path = mp.command_native({ "expand-path", "~~/shaders/anime4k/" .. name .. ".glsl" })
        mp.commandv("change-list", "glsl-shaders", "append", path)
    end
    msg.info("upscale: " .. mode)
end

-- ------------------------------------------------------------------ the app's state

-- {
--   episode = 2, next = 3, title = "…",
--   episodes = { {ep=1, watched=true, playing=false, source=true}, … },
--   danmaku = { available=true, enabled=true, loaded=true, state="matched", shown=1234 },
--   style = { opacity=0.8, font_size=48, scroll_secs=8, area=0.75 },
--   upscale = "off",
--   tracks = true,                                          (optional) menus for the file's own subtitle and audio tracks
--   hide = { danmaku=true, mini=true, episodes=true },      (optional) buttons an app has no use for
-- }
local function apply_state(json)
    local v, err = utils.parse_json(json)
    if type(v) ~= "table" then
        msg.warn("bad state: " .. tostring(err))
        return
    end
    state.app = v
    if state.ready_timer then
        state.ready_timer:kill()
        state.ready_timer = nil
    end
    apply_upscale(v.upscale)
    -- a menu that shows the app's state is rebuilt
    if state.menu and state.menu.rebuild then state.menu.rebuild() end
    request_render()
end

local function app()
    return state.app or {}
end

local function danmaku()
    return app().danmaku or {}
end

local function style()
    return app().style or {}
end

local function hidden(id)
    return type(app().hide) == "table" and app().hide[id] or false
end

-- ------------------------------------------------------------------ visibility

-- Only the visible bar needs these frequent updates. The app tracks playback
-- separately over IPC.
local function on_time_pos(_, v)
    state.time_pos = v or 0
    request_render()
end

local function on_cache_state(_, v)
    local ranges = {}
    if type(v) == "table" and type(v["seekable-ranges"]) == "table" then
        for _, r in ipairs(v["seekable-ranges"]) do
            if r.start and r["end"] then ranges[#ranges + 1] = { r.start, r["end"] } end
        end
    end
    state.ranges = ranges
    request_render()
end

local function show(for_secs)
    state.last_move = mp.get_time()
    if for_secs then state.show_until = math.max(state.show_until, mp.get_time() + for_secs) end
    if not state.visible then
        state.visible = true
        mp.observe_property("time-pos", "number", on_time_pos)
        mp.observe_property("demuxer-cache-state", "native", on_cache_state)
        -- Initial notifications can arrive after the first draw.
        on_time_pos(nil, mp.get_property_number("time-pos"))
        on_cache_state(nil, mp.get_property_native("demuxer-cache-state"))
    end
end

local function hide()
    if state.visible then
        state.visible = false
        mp.unobserve_property(on_time_pos)
        mp.unobserve_property(on_cache_state)
        state.hover = nil
        request_render()
    end
end

local function tick()
    if not state.visible then return end
    if state.menu or state.dragging or state.pause then return end
    local now = mp.get_time()
    if now < state.show_until then return end
    local over = state.mouse_in and state.progress and state.mouse.y >= state.progress.panel_y0
    if over then return end
    if now - state.last_move > opts.hide_after then hide() end
end

-- ------------------------------------------------------------------ menus

local function close_menu()
    if not state.menu then return end
    state.menu = nil
    mp.disable_key_bindings("aniwhale_menu")
    request_render()
end

-- items: { {label=, hint=, active=, disabled=, check=, on=function}, … }
local function open_menu(kind, anchor, title, items, rebuild)
    state.menu = { kind = kind, anchor = anchor, title = title, items = items, scroll = 0, hover = nil, rebuild = rebuild }
    -- the keyboard moves through it
    local sel = nil
    for i, it in ipairs(items) do
        if it.active then sel = i end
    end
    state.menu.sel = sel
    mp.enable_key_bindings("aniwhale_menu")
    show()
    request_render()
end

local function menu_move(d)
    local m = state.menu
    if not m or #m.items == 0 then return end
    local i = m.sel or (d > 0 and 0 or #m.items + 1)
    for _ = 1, #m.items do
        i = i + d
        if i < 1 then i = #m.items end
        if i > #m.items then i = 1 end
        if not m.items[i].disabled then break end
    end
    m.sel = i
    -- keep it in view
    if m.rows then
        if i - 1 < m.scroll then m.scroll = i - 1 end
        if i > m.scroll + m.rows then m.scroll = i - m.rows end
    end
    request_render()
end

local function menu_pick(i)
    local m = state.menu
    if not m then return end
    local it = m.items[i]
    if not it or it.disabled then return end
    if it.on then it.on() end
end

local function menu_select()
    local m = state.menu
    if m and m.sel then menu_pick(m.sel) end
end

local function speed_menu(anchor)
    local items = {}
    for _, s in ipairs(SPEEDS) do
        items[#items + 1] = {
            label = (s == 1 and "1.0× 正常" or string.format("%g×", s)),
            active = math.abs(state.speed - s) < 0.001,
            on = function()
                mp.set_property_number("speed", s)
                close_menu()
            end,
        }
    end
    open_menu("speed", anchor, "倍速", items)
end

local function upscale_menu(anchor)
    local items = {}
    local cur = app().upscale or state.applied_upscale or "off"
    for _, u in ipairs(UPSCALE) do
        items[#items + 1] = {
            label = u.label,
            hint = u.hint,
            active = cur == u.id,
            on = function()
                apply_upscale(u.id)
                if state.app then state.app.upscale = u.id end
                tell("aniwhale-upscale", u.id)
                close_menu()
            end,
        }
    end
    open_menu("upscale", anchor, "超分辨率", items)
end

local function episodes_menu(anchor)
    local function build()
        local items = {}
        local eps = app().episodes or {}
        if #eps == 0 then
            items[1] = { label = "這部作品沒有集數資料", disabled = true }
        end
        for _, e in ipairs(eps) do
            local hint
            if e.playing then
                hint = "正在播放"
            elseif not e.source then
                hint = "沒有來源"
            elseif e.watched then
                hint = "看過"
            end
            local n = e.ep
            items[#items + 1] = {
                label = string.format("第 %d 集", n),
                hint = hint,
                active = e.playing and true or false,
                check = e.watched and true or false,
                disabled = (not e.source) or e.playing,
                on = function()
                    tell("aniwhale-play-episode", tostring(n))
                    mp.osd_message(string.format("正在切換到第 %d 集…", n), 3)
                    close_menu()
                end,
            }
        end
        return items
    end
    open_menu("episodes", anchor, "選集", build(), function()
        local m = state.menu
        if m and m.kind == "episodes" then m.items = build() end
    end)
end

local function danmaku_menu(anchor)
    local function root()
        local items = {}
        local st = style()
        for _, c in ipairs(STYLE_CHOICES) do
            local v = st[c.key]
            items[#items + 1] = {
                label = c.label,
                hint = v and c.show(v) or "—",
                arrow = true,
                on = function()
                    -- the choices of this one value, with a way back
                    local sub = { { label = "‹ 返回", on = function() state.menu.items = root(); state.menu.in_sub = false; state.menu.sel = nil; state.menu.scroll = 0; request_render() end } }
                    local cur = style()[c.key]
                    for _, val in ipairs(c.values) do
                        sub[#sub + 1] = {
                            label = c.show(val),
                            active = cur and math.abs(cur - val) < 1e-6 or false,
                            on = function()
                                tell("aniwhale-danmaku-style", c.key, tostring(val))
                                state.menu.items = root()
                                state.menu.in_sub = false
                                state.menu.sel = nil
                                request_render()
                            end,
                        }
                    end
                    state.menu.in_sub = true
                    state.menu.items = sub
                    state.menu.sel = nil
                    state.menu.scroll = 0
                    request_render()
                end,
            }
        end
        local d = danmaku()
        items[#items + 1] = {
            label = d.enabled and "關閉這部影片的彈幕" or "顯示這部影片的彈幕",
            hint = d.shown and d.shown > 0 and string.format("%d 條", d.shown) or nil,
            disabled = not d.available,
            on = function()
                tell("aniwhale-danmaku-toggle")
                close_menu()
            end,
        }
        return items
    end
    open_menu("danmaku", anchor, "彈幕設定", root(), function()
        local m = state.menu
        if m and m.kind == "danmaku" and not m.in_sub then m.items = root() end
    end)
end

-- the file's own tracks; mpv holds the choice
local function tracks_menu(kind, anchor)
    local prop = kind == "sub" and "sid" or "aid"
    local items = {}
    local function add(id, label, hint, active)
        items[#items + 1] = {
            label = label,
            hint = hint,
            active = active,
            on = function()
                mp.set_property(prop, id)
                close_menu()
            end,
        }
    end
    local chosen = false
    for _, t in ipairs(mp.get_property_native("track-list") or {}) do
        if t.type == kind and not t.albumart then
            local name = t.title or t.lang or string.format("第 %d 軌", t.id)
            local hint = (t.codec or ""):upper():gsub("^HDMV_PGS_SUBTITLE$", "PGS"):gsub("^SUBRIP$", "SRT")
            if t.title and t.lang then hint = t.lang .. " · " .. hint end
            if t["demux-channel-count"] then hint = string.format("%s %d 聲道", hint, t["demux-channel-count"]) end
            -- a second subtitle is selected too, but `sid` does not hold it
            local active = t.selected and (t["main-selection"] or 0) == 0 or false
            chosen = chosen or active
            add(tostring(t.id), utf8_cut(name, 16), hint, active)
        end
    end
    if #items == 0 then
        items[1] = { label = kind == "sub" and "沒有字幕" or "沒有音軌", disabled = true }
    elseif kind == "sub" then
        add("no", "關閉字幕", nil, not chosen)
    end
    open_menu(kind, anchor, kind == "sub" and "字幕" or "音軌", items)
end

local function open_menu_kind(kind)
    if kind == "speed" then speed_menu("speed")
    elseif kind == "episodes" then episodes_menu("episodes")
    elseif kind == "danmaku" then danmaku_menu("danmaku_settings")
    elseif kind == "upscale" then upscale_menu("upscale")
    elseif kind == "sub" or kind == "audio" then tracks_menu(kind, kind)
    end
end

-- ------------------------------------------------------------------ actions

local function toggle_menu(kind)
    if state.menu and state.menu.kind == kind then
        close_menu()
    else
        close_menu()
        open_menu_kind(kind)
    end
end

local function next_ok()
    return app().next ~= nil
end

local ACTIONS = {
    play = function() mp.commandv("cycle", "pause") end,
    next = function()
        if next_ok() then
            tell("aniwhale-next")
            mp.osd_message(string.format("正在切換到第 %d 集…", app().next), 3)
        end
    end,
    danmaku = function()
        if danmaku().available then
            tell("aniwhale-danmaku-toggle")
        else
            mp.osd_message("這部影片還沒有彈幕資料", 2)
        end
    end,
    danmaku_settings = function() toggle_menu("danmaku") end,
    upscale = function() toggle_menu("upscale") end,
    speed = function() toggle_menu("speed") end,
    sub = function() toggle_menu("sub") end,
    audio = function() toggle_menu("audio") end,
    mini = function()
        mp.set_property_bool("fullscreen", false)
        tell("aniwhale-mini")
        close_menu()
    end,
    episodes = function() toggle_menu("episodes") end,
    fullscreen = function()
        close_menu()
        mp.commandv("cycle", "fullscreen")
    end,
}

local function tooltip_of(id)
    local a = app()
    if id == "play" then return state.pause and "播放（空白鍵）" or "暫停（空白鍵）" end
    if id == "next" then
        if a.next then return string.format("下一集：第 %d 集", a.next) end
        if a.episode and a.episodes then
            for _, e in ipairs(a.episodes) do
                if e.ep == a.episode + 1 then return "下一集沒有來源" end
            end
        end
        return "沒有下一集"
    end
    if id == "danmaku" then
        local d = danmaku()
        if not d.available then return "還沒有彈幕資料" end
        return d.enabled and "關閉彈幕（d）" or "顯示彈幕（d）"
    end
    if id == "danmaku_settings" then return "彈幕設定" end
    if id == "upscale" then
        local cur = a.upscale or state.applied_upscale or "off"
        for _, u in ipairs(UPSCALE) do
            if u.id == cur then return "超分辨率：" .. u.label end
        end
        return "超分辨率"
    end
    if id == "speed" then return "倍速" end
    if id == "sub" then return "字幕" end
    if id == "audio" then return "音軌" end
    if id == "mini" then return "小窗（回到書架，影片在右下角繼續播）" end
    if id == "episodes" then return "選集" end
    if id == "fullscreen" then return state.fullscreen and "離開全螢幕（f）" or "全螢幕（f）" end
    return nil
end

-- counts characters (for a rough text width)
local function utf8_len(s)
    local n = 0
    for _ in s:gmatch("[%z\1-\127\194-\244][\128-\191]*") do n = n + 1 end
    return n
end

-- ------------------------------------------------------------------ drawing helpers

local Ass = {}
Ass.__index = Ass

function Ass.new()
    return setmetatable({ parts = {} }, Ass)
end

function Ass:add(s)
    self.parts[#self.parts + 1] = s
end

function Ass:text()
    return table.concat(self.parts, "\n")
end

-- a filled shape; `path` in pixels; fill colour, alpha, border colour/width
local function shape(ass, path, fill, a, bord, bordcol)
    ass:add(string.format("{\\an7\\pos(0,0)\\bord%s\\shad0\\1c%s\\1a%s\\3c%s\\3a%s\\p1}%s{\\p0}", bord or 0, col(fill), alpha(a or 0), col(bordcol or fill), alpha(a or 0), path))
end

local function rect(x0, y0, x1, y1)
    return string.format("m %.1f %.1f l %.1f %.1f l %.1f %.1f l %.1f %.1f", x0, y0, x1, y0, x1, y1, x0, y1)
end

local function round_rect(x0, y0, x1, y1, r)
    r = math.min(r, (x1 - x0) / 2, (y1 - y0) / 2)
    local c = 0.552 * r
    return table.concat({
        string.format("m %.1f %.1f", x0 + r, y0),
        string.format("l %.1f %.1f", x1 - r, y0),
        string.format("b %.1f %.1f %.1f %.1f %.1f %.1f", x1 - r + c, y0, x1, y0 + r - c, x1, y0 + r),
        string.format("l %.1f %.1f", x1, y1 - r),
        string.format("b %.1f %.1f %.1f %.1f %.1f %.1f", x1, y1 - r + c, x1 - r + c, y1, x1 - r, y1),
        string.format("l %.1f %.1f", x0 + r, y1),
        string.format("b %.1f %.1f %.1f %.1f %.1f %.1f", x0 + r - c, y1, x0, y1 - r + c, x0, y1 - r),
        string.format("l %.1f %.1f", x0, y0 + r),
        string.format("b %.1f %.1f %.1f %.1f %.1f %.1f", x0, y0 + r - c, x0 + r - c, y0, x0 + r, y0),
    }, " ")
end

local function circle(cx, cy, r)
    return round_rect(cx - r, cy - r, cx + r, cy + r, r)
end

-- a thick line from (x0,y0) to (x1,y1), width w (as a quad)
local function line(x0, y0, x1, y1, w)
    local dx, dy = x1 - x0, y1 - y0
    local len = math.sqrt(dx * dx + dy * dy)
    if len == 0 then return "" end
    local nx, ny = -dy / len * w / 2, dx / len * w / 2
    return string.format("m %.1f %.1f l %.1f %.1f l %.1f %.1f l %.1f %.1f", x0 + nx, y0 + ny, x1 + nx, y1 + ny, x1 - nx, y1 - ny, x0 - nx, y0 - ny)
end

local function text(ass, x, y, an, size, s, rgb, a, bold)
    ass:add(string.format("{\\an%d\\pos(%.1f,%.1f)\\fn%s\\fs%.1f\\bord0\\shad0\\1c%s\\1a%s%s}%s", an, x, y, opts.font, size, col(rgb or "FFFFFF"), alpha(a or 0), bold and "\\b1" or "", esc(s)))
end

-- ------------------------------------------------------------------ icons (24-unit grid, filled or outlined)

-- each icon: function(cx, cy, s) → list of {path, outline_width or nil}
local ICONS = {}

local function g(cx, cy, s, ux, uy)
    return cx + (ux - 12) * s, cy + (uy - 12) * s
end

ICONS.play = function(cx, cy, s)
    local x0, y0 = g(cx, cy, s, 7, 4)
    local x1, y1 = g(cx, cy, s, 20, 12)
    local x2, y2 = g(cx, cy, s, 7, 20)
    return { { string.format("m %.1f %.1f l %.1f %.1f l %.1f %.1f", x0, y0, x1, y1, x2, y2) } }
end

ICONS.pause = function(cx, cy, s)
    local ax0, ay0 = g(cx, cy, s, 6, 4)
    local ax1, ay1 = g(cx, cy, s, 10, 20)
    local bx0, by0 = g(cx, cy, s, 14, 4)
    local bx1, by1 = g(cx, cy, s, 18, 20)
    return { { round_rect(ax0, ay0, ax1, ay1, 1.2 * s) .. " " .. round_rect(bx0, by0, bx1, by1, 1.2 * s) } }
end

ICONS.next = function(cx, cy, s)
    local x0, y0 = g(cx, cy, s, 5, 4)
    local x1, y1 = g(cx, cy, s, 16, 12)
    local x2, y2 = g(cx, cy, s, 5, 20)
    local bx0, by0 = g(cx, cy, s, 17, 4)
    local bx1, by1 = g(cx, cy, s, 20, 20)
    return { { string.format("m %.1f %.1f l %.1f %.1f l %.1f %.1f ", x0, y0, x1, y1, x2, y2) .. round_rect(bx0, by0, bx1, by1, 1 * s) } }
end

-- a speech bubble (outline) with lines inside; `off`: a slash through it
local function bubble(cx, cy, s, off, inner)
    local x0, y0 = g(cx, cy, s, 3, 4)
    local x1, y1 = g(cx, cy, s, 21, 17)
    local parts = {}
    local tail_x, tail_y = g(cx, cy, s, 7, 21)
    local tx0, _ = g(cx, cy, s, 6, 17)
    local tx1, _ = g(cx, cy, s, 10, 17)
    parts[#parts + 1] = { round_rect(x0, y0, x1, y1, 3 * s), 1.6 * s }
    parts[#parts + 1] = { string.format("m %.1f %.1f l %.1f %.1f l %.1f %.1f", tx0, y1 - 0.5 * s, tail_x, tail_y, tx1, y1 - 0.5 * s) }
    for _, l in ipairs(inner) do
        local lx0, ly = g(cx, cy, s, l[1], l[3])
        local lx1, _ = g(cx, cy, s, l[2], l[3])
        parts[#parts + 1] = { line(lx0, ly, lx1, ly, 1.6 * s) }
    end
    if off then
        local sx0, sy0 = g(cx, cy, s, 4, 21)
        local sx1, sy1 = g(cx, cy, s, 21, 3)
        parts[#parts + 1] = { line(sx0, sy0, sx1, sy1, 2 * s) }
    end
    return parts
end

ICONS.danmaku_on = function(cx, cy, s) return bubble(cx, cy, s, false, { { 7, 17, 8.5 }, { 7, 13, 12.5 } }) end
ICONS.danmaku_off = function(cx, cy, s) return bubble(cx, cy, s, true, { { 7, 17, 8.5 }, { 7, 13, 12.5 } }) end
ICONS.danmaku_settings = function(cx, cy, s)
    local parts = bubble(cx, cy, s, false, { { 7, 17, 8.5 }, { 7, 17, 12.5 } })
    -- two knobs on the lines: a slider look
    local k1x, k1y = g(cx, cy, s, 10, 8.5)
    local k2x, k2y = g(cx, cy, s, 14.5, 12.5)
    parts[#parts + 1] = { circle(k1x, k1y, 1.9 * s) }
    parts[#parts + 1] = { circle(k2x, k2y, 1.9 * s) }
    return parts
end

ICONS.mini = function(cx, cy, s)
    local x0, y0 = g(cx, cy, s, 3, 5)
    local x1, y1 = g(cx, cy, s, 21, 19)
    local ix0, iy0 = g(cx, cy, s, 12, 12)
    local ix1, iy1 = g(cx, cy, s, 19, 17)
    return { { round_rect(x0, y0, x1, y1, 2 * s), 1.6 * s }, { round_rect(ix0, iy0, ix1, iy1, 1 * s) } }
end

ICONS.episodes = function(cx, cy, s)
    local parts = {}
    for i, uy in ipairs({ 6, 12, 18 }) do
        local lx0, ly = g(cx, cy, s, 9, uy)
        local lx1, _ = g(cx, cy, s, 21, uy)
        parts[#parts + 1] = { line(lx0, ly, lx1, ly, 2 * s) }
        local dx, dy = g(cx, cy, s, 4.5, uy)
        if i == 2 then
            local tx0, ty0 = g(cx, cy, s, 3, uy - 2.5)
            local tx1, ty1 = g(cx, cy, s, 7, uy)
            local tx2, ty2 = g(cx, cy, s, 3, uy + 2.5)
            parts[#parts + 1] = { string.format("m %.1f %.1f l %.1f %.1f l %.1f %.1f", tx0, ty0, tx1, ty1, tx2, ty2) }
        else
            parts[#parts + 1] = { circle(dx, dy, 1.3 * s) }
        end
    end
    return parts
end

-- four corner brackets; `inward` when full screen (they point to the middle)
local function corners(cx, cy, s, inward)
    local parts = {}
    local w = 2 * s
    local len = 6 * s
    local o = 3.5 -- grid inset
    local cs = { { o, o, 1, 1 }, { 24 - o, o, -1, 1 }, { o, 24 - o, 1, -1 }, { 24 - o, 24 - o, -1, -1 } }
    for _, c in ipairs(cs) do
        local px, py = g(cx, cy, s, c[1], c[2])
        local dx, dy = c[3], c[4]
        if inward then
            -- the corner sits inside: the L opens outward
            local ix, iy = px + dx * len, py + dy * len
            parts[#parts + 1] = { line(ix, iy, ix - dx * len, iy, w) }
            parts[#parts + 1] = { line(ix, iy, ix, iy - dy * len, w) }
        else
            parts[#parts + 1] = { line(px, py, px + dx * len, py, w) }
            parts[#parts + 1] = { line(px, py, px, py + dy * len, w) }
        end
    end
    return parts
end

ICONS.fullscreen = function(cx, cy, s) return corners(cx, cy, s, false) end
ICONS.unfullscreen = function(cx, cy, s) return corners(cx, cy, s, true) end

ICONS.check = function(cx, cy, s)
    local x0, y0 = g(cx, cy, s, 5, 12.5)
    local x1, y1 = g(cx, cy, s, 10, 17.5)
    local x2, y2 = g(cx, cy, s, 19, 7)
    return { { line(x0, y0, x1, y1, 2.2 * s) }, { line(x1, y1, x2, y2, 2.2 * s) } }
end

ICONS.arrow = function(cx, cy, s)
    local x0, y0 = g(cx, cy, s, 10, 7)
    local x1, y1 = g(cx, cy, s, 15, 12)
    local x2, y2 = g(cx, cy, s, 10, 17)
    return { { line(x0, y0, x1, y1, 1.8 * s) }, { line(x1, y1, x2, y2, 1.8 * s) } }
end

local function draw_icon(ass, name, cx, cy, s, rgb, a)
    local f = ICONS[name]
    if not f then return end
    for _, p in ipairs(f(cx, cy, s)) do
        if p[2] then
            -- an outline: transparent fill, the border carries the colour
            ass:add(string.format("{\\an7\\pos(0,0)\\bord%.2f\\shad0\\1a&HFF&\\3c%s\\3a%s\\p1}%s{\\p0}", p[2], col(rgb), alpha(a), p[1]))
        else
            shape(ass, p[1], rgb, a)
        end
    end
end

-- ------------------------------------------------------------------ the render

local function hit(box, x, y)
    return box and x >= box.x0 and x <= box.x1 and y >= box.y0 and y <= box.y1
end

local function progress_fraction()
    if not state.duration or state.duration <= 0 then return 0 end
    return clamp(state.time_pos / state.duration, 0, 1)
end

-- the progress line: track, cached ranges, played part, handle, hover time
local function draw_progress(ass, x0, x1, y, thick, handle_r, hovering)
    local w = x1 - x0
    local frac = progress_fraction()
    local hover_t = hovering and state.hover == "progress"
    local t = hover_t and thick * 1.6 or thick
    shape(ass, round_rect(x0, y - t / 2, x1, y + t / 2, t / 2), "FFFFFF", 0xA0)
    if state.duration > 0 then
        for _, r in ipairs(state.ranges) do
            local a = x0 + w * clamp(r[1] / state.duration, 0, 1)
            local b = x0 + w * clamp(r[2] / state.duration, 0, 1)
            if b > a then shape(ass, round_rect(a, y - t / 2, b, y + t / 2, t / 2), "FFFFFF", 0x70) end
        end
    end
    local px = x0 + w * frac
    if px > x0 then shape(ass, round_rect(x0, y - t / 2, px, y + t / 2, t / 2), opts.accent, 0) end
    local r = handle_r * ((hover_t or state.dragging) and 1.25 or 1)
    shape(ass, circle(px, y, r), opts.accent, 0)
    shape(ass, circle(px, y, r * 0.45), "FFFFFF", 0)
    if hover_t and state.duration > 0 and state.mouse_in then
        local mx = clamp(state.mouse.x, x0, x1)
        local tt = (mx - x0) / w * state.duration
        local s = state.scale
        local label = fmt_time(tt)
        local tw = (#label * 7.5 + 12) * s
        local bx = clamp(mx - tw / 2, x0, x1 - tw)
        shape(ass, round_rect(bx, y - 34 * s, bx + tw, y - 14 * s, 4 * s), "000000", 0x30)
        text(ass, bx + tw / 2, y - 24 * s, 5, 12 * s, label, "FFFFFF", 0)
    end
    state.progress = { x0 = x0, x1 = x1, y0 = y - 10 * state.scale, y1 = y + 10 * state.scale }
end

local function add_button(id, cx, cy, half_w, half_h, draw)
    local b = { id = id, x0 = cx - half_w, y0 = cy - half_h, x1 = cx + half_w, y1 = cy + half_h, cx = cx, cy = cy }
    state.buttons[#state.buttons + 1] = b
    draw(b)
end

local function button_alpha(id, enabled)
    if not enabled then return 0xA8 end
    if state.hover == id then return 0x00 end
    return 0x28
end

local function render_menu(ass)
    local m = state.menu
    if not m then return end
    local s = state.scale
    local row_h = 34 * s
    local width = (m.kind == "danmaku" and 260 or (m.kind == "episodes" and 220 or ((m.kind == "sub" or m.kind == "audio") and 360 or 230))) * s
    local pad = 6 * s
    local title_h = 30 * s
    -- above the anchor button, kept inside the window
    local anchor = nil
    for _, b in ipairs(state.buttons) do
        if b.id == m.anchor then anchor = b end
    end
    local panel_top = state.progress and state.progress.panel_y0 or state.osd_h
    local avail = panel_top - 24 * s - title_h - pad * 2
    local rows = math.max(1, math.min(#m.items, math.floor(avail / row_h)))
    m.rows = rows
    m.scroll = clamp(m.scroll, 0, math.max(0, #m.items - rows))
    local h = title_h + rows * row_h + pad * 2
    local x = anchor and (anchor.cx - width / 2) or (state.osd_w - width) / 2
    x = clamp(x, 12 * s, state.osd_w - width - 12 * s)
    local y1 = panel_top - 12 * s
    local y0 = y1 - h
    m.box = { x0 = x, y0 = y0, x1 = x + width, y1 = y1 }
    shape(ass, round_rect(x, y0, x + width, y1, 8 * s), "0F1115", 0x18)
    text(ass, x + 14 * s, y0 + title_h / 2 + pad / 2, 4, 12 * s, m.title, "FFFFFF", 0x60)
    m.item_boxes = {}
    for r = 1, rows do
        local i = r + m.scroll
        local it = m.items[i]
        if not it then break end
        local ry0 = y0 + pad + title_h + (r - 1) * row_h
        local ry1 = ry0 + row_h
        m.item_boxes[i] = { x0 = x, y0 = ry0, x1 = x + width, y1 = ry1 }
        local hovered = (m.hover == i) or (m.sel == i)
        if hovered and not it.disabled then
            shape(ass, round_rect(x + pad, ry0 + 2 * s, x + width - pad, ry1 - 2 * s, 6 * s), "FFFFFF", 0xE0)
        end
        local a = it.disabled and 0x90 or 0x00
        local label_x = x + 36 * s
        if it.check or it.active then
            draw_icon(ass, "check", x + 22 * s, (ry0 + ry1) / 2, 0.6 * s, it.active and opts.accent or "FFFFFF", it.active and 0 or (it.disabled and 0x90 or 0x40))
        end
        text(ass, label_x, (ry0 + ry1) / 2, 4, 13 * s, it.label, it.active and opts.accent or "FFFFFF", a)
        if it.hint then
            text(ass, x + width - (it.arrow and 30 or 14) * s, (ry0 + ry1) / 2, 6, 11.5 * s, it.hint, "FFFFFF", it.disabled and 0xA0 or 0x60)
        end
        if it.arrow then
            draw_icon(ass, "arrow", x + width - 16 * s, (ry0 + ry1) / 2, 0.6 * s, "FFFFFF", 0x60)
        end
    end
    if #m.items > rows then
        -- a scroll hint
        local track_y0 = y0 + pad + title_h
        local track_h = rows * row_h
        local th = math.max(20 * s, track_h * rows / #m.items)
        local ty = track_y0 + (track_h - th) * (m.scroll / math.max(1, #m.items - rows))
        shape(ass, round_rect(x + width - 4 * s, ty, x + width - 2 * s, ty + th, s), "FFFFFF", 0x80)
    end
end

local function render_full(ass, W, H, s)
    local margin = 16 * s
    local panel_h = 66 * s
    local x0, x1 = margin, W - margin
    local y1 = H - margin
    local y0 = y1 - panel_h
    shape(ass, round_rect(x0, y0, x1, y1, 10 * s), "0B0D12", opts.panel_alpha)
    -- the progress line across the top of the panel
    draw_progress(ass, x0 + 16 * s, x1 - 16 * s, y0 + 14 * s, 3 * s, 6 * s, state.visible)
    state.progress.panel_y0 = y0
    local row_y = y0 + 44 * s
    local icon = 0.85 * s
    local half = 16 * s
    local a = app()
    -- left: play/pause, next, time
    local x = x0 + 28 * s
    add_button("play", x, row_y, half, half, function(b)
        draw_icon(ass, state.pause and "play" or "pause", b.cx, b.cy, icon, "FFFFFF", button_alpha("play", true))
    end)
    x = x + 40 * s
    add_button("next", x, row_y, half, half, function(b)
        draw_icon(ass, "next", b.cx, b.cy, icon, "FFFFFF", button_alpha("next", next_ok()))
    end)
    x = x + 34 * s
    text(ass, x, row_y, 4, 13 * s, fmt_time(state.time_pos) .. " / " .. fmt_time(state.duration), "FFFFFF", 0x10)
    -- middle: danmaku on/off, danmaku settings; the place of the "send" box stays empty
    local mid = (x0 + x1) / 2
    local d = danmaku()
    if not hidden("danmaku") then
        add_button("danmaku", mid - 60 * s, row_y, half, half, function(b)
            local name = (d.enabled and d.available) and "danmaku_on" or "danmaku_off"
            local al = button_alpha("danmaku", d.available)
            if d.enabled and d.available and not d.loaded then al = math.max(al, 0x70) end
            draw_icon(ass, name, b.cx, b.cy, icon, (d.enabled and d.loaded) and opts.accent or "FFFFFF", al)
        end)
        add_button("danmaku_settings", mid - 20 * s, row_y, half, half, function(b)
            draw_icon(ass, "danmaku_settings", b.cx, b.cy, icon, "FFFFFF", button_alpha("danmaku_settings", true))
        end)
    end
    -- right: 超分辨率, 倍速, 小窗, 選集, 全螢幕
    local rx = x1 - 28 * s
    add_button("fullscreen", rx, row_y, half, half, function(b)
        draw_icon(ass, state.fullscreen and "unfullscreen" or "fullscreen", b.cx, b.cy, icon, "FFFFFF", button_alpha("fullscreen", true))
    end)
    if not hidden("episodes") then
        rx = rx - 40 * s
        add_button("episodes", rx, row_y, half, half, function(b)
            draw_icon(ass, "episodes", b.cx, b.cy, icon, state.menu and state.menu.kind == "episodes" and opts.accent or "FFFFFF", button_alpha("episodes", true))
        end)
    end
    if not hidden("mini") then
        rx = rx - 40 * s
        add_button("mini", rx, row_y, half, half, function(b)
            draw_icon(ass, "mini", b.cx, b.cy, icon, "FFFFFF", button_alpha("mini", true))
        end)
    end
    rx = rx - 44 * s
    local speed_label = math.abs(state.speed - 1) < 0.001 and "倍速" or string.format("%g×", state.speed)
    add_button("speed", rx, row_y, 22 * s, half, function(b)
        local on = state.menu and state.menu.kind == "speed"
        text(ass, b.cx, b.cy, 5, 13 * s, speed_label, (on or math.abs(state.speed - 1) >= 0.001) and opts.accent or "FFFFFF", button_alpha("speed", true))
    end)
    rx = rx - 64 * s
    add_button("upscale", rx, row_y, 30 * s, half, function(b)
        local cur = a.upscale or state.applied_upscale or "off"
        local on = (state.menu and state.menu.kind == "upscale") or cur ~= "off"
        text(ass, b.cx, b.cy, 5, 13 * s, "超分辨率", on and opts.accent or "FFFFFF", button_alpha("upscale", true))
        if cur ~= "off" then shape(ass, circle(b.cx + 30 * s, b.cy - 7 * s, 2.2 * s), opts.accent, 0) end
    end)
    if a.tracks then
        rx = rx - 18 * s
        for _, t in ipairs({ { "audio", "音軌" }, { "sub", "字幕" } }) do
            local id, label = t[1], t[2]
            rx = rx - 46 * s
            add_button(id, rx, row_y, 20 * s, half, function(b)
                text(ass, b.cx, b.cy, 5, 13 * s, label, state.menu and state.menu.kind == id and opts.accent or "FFFFFF", button_alpha(id, true))
            end)
        end
    end
    -- the tooltip of the hovered button
    if state.hover and not state.menu then
        for _, b in ipairs(state.buttons) do
            if b.id == state.hover then
                local tip = tooltip_of(b.id)
                if tip then
                    local tw = (utf8_len(tip) * 13 + 16) * s
                    local bx = clamp(b.cx - tw / 2, x0, x1 - tw)
                    local ty = y0 - 8 * s
                    shape(ass, round_rect(bx, ty - 26 * s, bx + tw, ty, 5 * s), "000000", 0x30)
                    text(ass, bx + tw / 2, ty - 13 * s, 5, 12 * s, tip, "FFFFFF", 0)
                end
            end
        end
    end
end

local function render_mini(ass, W, H, s)
    local panel_h = 30 * s
    local y0 = H - panel_h
    shape(ass, rect(0, y0, W, H), "0B0D12", opts.panel_alpha)
    local half = 11 * s
    add_button("play", 16 * s, y0 + panel_h / 2 + 3 * s, half, half, function(b)
        draw_icon(ass, state.pause and "play" or "pause", b.cx, b.cy, 0.6 * s, "FFFFFF", button_alpha("play", true))
    end)
    draw_progress(ass, 34 * s, W - 12 * s, y0 + panel_h / 2 + 3 * s, 2.5 * s, 4.5 * s, true)
    state.progress.panel_y0 = y0
end

local function update_mouse_area()
    local W, H = state.osd_w, state.osd_h
    if state.menu then
        mp.set_mouse_area(0, 0, W, H, "aniwhale_bar")
    elseif state.visible and state.progress then
        mp.set_mouse_area(0, state.progress.panel_y0 - 36 * state.scale, W, H, "aniwhale_bar")
    else
        -- nothing of ours to click: mpv's own handling (a double-click goes full screen)
        mp.set_mouse_area(0, 0, 0, 0, "aniwhale_bar")
    end
end

function state.render()
    local W, H = state.osd_w, state.osd_h
    state.buttons = {}
    if W == 0 or H == 0 then
        mp.set_osd_ass(0, 0, "")
        return
    end
    local ass = Ass.new()
    local s = state.scale
    if state.visible then
        if W / s < opts.mini_below then
            render_mini(ass, W, H, s)
        else
            render_full(ass, W, H, s)
        end
        render_menu(ass)
    else
        state.progress = nil
    end
    update_mouse_area()
    mp.set_osd_ass(W, H, ass:text())
end

-- ------------------------------------------------------------------ mouse

local function hovered_at(x, y)
    if state.menu and state.menu.item_boxes then
        for i, b in pairs(state.menu.item_boxes) do
            if hit(b, x, y) then return "menu", i end
        end
        if hit(state.menu.box, x, y) then return "menu", nil end
    end
    for _, b in ipairs(state.buttons) do
        if hit(b, x, y) then return b.id end
    end
    if state.progress and state.progress.x0 and hit(state.progress, x, y) then return "progress" end
    return nil
end

local function seek_to_mouse(exact)
    if not state.progress or not state.progress.x0 or state.duration <= 0 then return end
    local f = clamp((state.mouse.x - state.progress.x0) / (state.progress.x1 - state.progress.x0), 0, 1)
    mp.commandv("seek", f * 100, exact and "absolute-percent+exact" or "absolute-percent+keyframes")
end

local function on_mouse_pos(_, pos)
    if type(pos) ~= "table" then return end
    local moved = pos.x ~= state.mouse.x or pos.y ~= state.mouse.y
    state.mouse = { x = pos.x, y = pos.y }
    state.mouse_in = pos.hover and true or false
    if moved then
        state.last_move = mp.get_time()
        if not state.visible then show() end
    end
    local kind, idx = hovered_at(pos.x, pos.y)
    local changed = false
    if state.menu then
        local h = (kind == "menu") and idx or nil
        if h ~= state.menu.hover then
            state.menu.hover = h
            if h then state.menu.sel = h end
            changed = true
        end
    end
    local hover = (kind ~= "menu") and kind or nil
    if hover ~= state.hover then
        state.hover = hover
        changed = true
    end
    if state.dragging then
        seek_to_mouse(false)
        changed = true
    end
    if changed or state.hover == "progress" then request_render() end
end

local function on_mouse_down()
    show()
    local kind, idx = hovered_at(state.mouse.x, state.mouse.y)
    if kind == "menu" then
        if idx then menu_pick(idx) end
        return
    end
    if state.menu then
        local anchor = state.menu.anchor
        close_menu()
        if not kind or kind == anchor then
            state.pressed = nil
            return
        end
    end
    if kind == "progress" then
        state.dragging = true
        seek_to_mouse(false)
        request_render()
        return
    end
    state.pressed = kind
end

local function on_mouse_up()
    if state.dragging then
        state.dragging = false
        seek_to_mouse(true)
        request_render()
        return
    end
    local kind = hovered_at(state.mouse.x, state.mouse.y)
    if kind and kind == state.pressed and ACTIONS[kind] then
        ACTIONS[kind]()
        request_render()
    end
    state.pressed = nil
end

local function on_wheel(d)
    local m = state.menu
    if m then
        local scroll = clamp(m.scroll + d, 0, math.max(0, #m.items - (m.rows or 1)))
        if scroll == m.scroll then return end
        m.scroll = scroll
        -- The old hit boxes and keyboard selection belong to the previous rows.
        m.hover, m.sel, m.item_boxes = nil, nil, nil
        request_render()
    end
end

-- ------------------------------------------------------------------ mpv's properties

mp.observe_property("osd-dimensions", "native", function(_, d)
    if type(d) == "table" then
        state.osd_w, state.osd_h = d.w or 0, d.h or 0
        request_render()
    end
end)
mp.observe_property("display-hidpi-scale", "number", function(_, v)
    state.scale = (v and v > 0) and v or 1
    request_render()
end)
mp.observe_property("pause", "bool", function(_, v)
    state.pause = v and true or false
    if state.pause then show() end
    request_render()
end)
mp.observe_property("duration", "number", function(_, v)
    state.duration = v or 0
    request_render()
end)
mp.observe_property("speed", "number", function(_, v)
    state.speed = v or 1
    request_render()
end)
mp.observe_property("fullscreen", "bool", function(_, v)
    state.fullscreen = v and true or false
    request_render()
end)
mp.observe_property("mouse-pos", "native", on_mouse_pos)
mp.register_event("seek", function() show(1.5) end)
mp.register_event("file-loaded", function()
    -- a new file in the same player: ask the app again for its state
    if not state.ready_timer then
        state.ready_timer = mp.add_periodic_timer(1, ask_ready)
        ask_ready()
    end
end)

-- ------------------------------------------------------------------ key bindings

mp.set_key_bindings({
    { "mbtn_left", function() on_mouse_up() end, function() on_mouse_down() end },
    { "mbtn_left_dbl", "ignore" },
    { "mbtn_right", "ignore" },
    { "wheel_up", function() on_wheel(-1) end },
    { "wheel_down", function() on_wheel(1) end },
}, "aniwhale_bar", "force")
mp.enable_key_bindings("aniwhale_bar", "allow-hide-cursor")
mp.set_mouse_area(0, 0, 0, 0, "aniwhale_bar")

mp.set_key_bindings({
    { "up", function() menu_move(-1) end },
    { "down", function() menu_move(1) end },
    { "enter", function() menu_select() end },
    { "kp_enter", function() menu_select() end },
    { "esc", function() close_menu() end },
    { "left", function()
        local m = state.menu
        if m and m.items[1] and m.items[1].label == "‹ 返回" then menu_pick(1) else close_menu() end
    end },
    { "right", function()
        local m = state.menu
        if m and m.sel and m.items[m.sel] and m.items[m.sel].arrow then menu_pick(m.sel) end
    end },
}, "aniwhale_menu", "force")

-- ------------------------------------------------------------------ script messages

mp.register_script_message("aniwhale-state", apply_state)
mp.register_script_message("aniwhale-show", function(secs)
    show(tonumber(secs) or 5)
end)
mp.register_script_message("aniwhale-menu", function(kind)
    show(10)
    close_menu()
    open_menu_kind(kind)
end)
mp.register_script_message("aniwhale-close-menu", function() close_menu() end)

-- ------------------------------------------------------------------ start

mp.add_periodic_timer(0.1, tick)
state.ready_timer = mp.add_periodic_timer(1, ask_ready)
ask_ready()
show()
