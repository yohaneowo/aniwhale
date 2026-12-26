-- From the repo root: mpv --no-config --idle=yes --vo=null --script=tools/test_osc.lua
-- Hold back initial observer notifications until after the first draw.
local function test()
    local now, tick, pending, ass = 0
    local observers, messages, properties = {}, {}, {}
    function mp.get_time() return now end
    function mp.add_periodic_timer(seconds, fn)
        if seconds < 1 then tick = fn end
    end
    function mp.add_timeout(_, fn) pending = fn end
    function mp.set_osd_ass(_, _, data) ass = data end
    function mp.register_script_message(name, fn) messages[name] = fn end
    function mp.observe_property(name, _, fn)
        assert(not observers[name], "duplicate observer for " .. name)
        observers[name] = fn
    end
    function mp.unobserve_property(fn)
        for name, callback in pairs(observers) do
            if callback == fn then observers[name] = nil end
        end
    end
    function mp.get_property_number(name) return properties[name] end
    local native = mp.get_property_native
    function mp.get_property_native(name)
        if name == "demuxer-cache-state" then return properties[name] end
        return native(name)
    end

    local function draw()
        local render = assert(pending, "no redraw scheduled")
        pending, ass = nil, nil
        render()
        return assert(ass, "missing OSD update")
    end

    dofile("src-tauri/mpv-config/scripts/aniwhale.lua")
    observers["osd-dimensions"](nil, { w = 1280, h = 720 })
    observers.duration(nil, 120)
    local empty = draw()

    local function cycle(position, cache)
        now = now + 10
        tick()
        assert(draw() == "")
        assert(not observers["time-pos"] and not observers["demuxer-cache-state"])
        assert(observers.pause and observers["mouse-pos"] and observers.fullscreen)

        properties["time-pos"], properties["demuxer-cache-state"] = position, cache
        messages["aniwhale-show"]("1")
        messages["aniwhale-show"]("1")
        local first = draw()
        observers["time-pos"](nil, position)
        observers["demuxer-cache-state"](nil, cache)
        assert(first ~= "" and first == draw(), "stale progress on first draw")
        return first
    end

    local cached = cycle(42, { ["seekable-ranges"] = { { start = 30, ["end"] = 80 } } })
    local uncached = cycle(42, nil)
    assert(cached ~= uncached and uncached ~= empty)
    assert(cycle(nil, nil) == empty, "progress survived stream loss")
end

local ok, err = pcall(test)
if not ok then mp.msg.error(err) end
mp.commandv("quit", ok and 0 or 1)
