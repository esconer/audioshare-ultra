-- mpv-audioshare-sync.lua
-- Polls AudioShare's localhost lip-sync endpoint and adjusts mpv's audio-delay
-- only when the recommended delay changes. Restores audio-delay to 0 when
-- AudioShare stops streaming, becomes unreachable, or mpv exits.

local ENDPOINT = "http://127.0.0.1:19847/v1/lipsync"
local POLL_INTERVAL_S = 0.5

local last_delay_ms = 0
local in_flight = false

local function set_delay_ms(delay_ms)
    if delay_ms == last_delay_ms then
        return
    end
    last_delay_ms = delay_ms
    mp.set_property_number("audio-delay", delay_ms / 1000.0)
end

local function handle_response(success, result, _err)
    in_flight = false
    if not success or not result or result.status ~= 0 or not result.stdout then
        set_delay_ms(0)
        return
    end

    local body = result.stdout
    local streaming = body:match('"streaming"%s*:%s*(true)')
    if not streaming then
        set_delay_ms(0)
        return
    end

    local delay_str = body:match('"recommended_audio_delay_ms"%s*:%s*(-?%d+)')
    local delay_ms = tonumber(delay_str) or 0
    set_delay_ms(delay_ms)
end

local function poll_lipsync()
    if in_flight then
        return
    end
    in_flight = true
    mp.command_native_async({
        name = "subprocess",
        playback_only = false,
        capture_stdout = true,
        capture_stderr = false,
        args = { "curl", "-fsS", "--noproxy", "*", "--proto", "=http,https", "--max-time", "0.3", ENDPOINT },
    }, handle_response)
end

mp.add_periodic_timer(POLL_INTERVAL_S, poll_lipsync)

mp.register_event("shutdown", function()
    mp.set_property_number("audio-delay", 0)
end)
