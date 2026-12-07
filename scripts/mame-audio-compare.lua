-- MAME autoboot harness for the audio comparison (`docs/AUDIO-FIXES.md`).
--
-- It injects the same input schedule as an `audio --input` script (the default is the
-- coin@1150 / start@1200 / A every 30 / right every 180 curve used in the docs), records MAME's
-- mixer to a WAV (`-wavwrite`), and logs the in-match byte `$10A786` so the two runs can be
-- aligned. MAME honours only one `-autoboot_script`, so injection and logging live together here.
--
-- Run (from a checkout that has `games/mame/mame` and `games/romsets`):
--
--   ./games/mame/mame kof98 -rompath games/romsets -video none -sound none -nothrottle \
--       -skip_gameinfo -wavwrite /tmp/mame.wav \
--       -autoboot_script portable-kof98/scripts/mame-audio-compare.lua
--
-- `-sound none` still taps the mixer for `-wavwrite` (measured), so the WAV is real.

local LIMIT = 6000 -- frames (~101 s at 59.18 Hz); MAME exits here

local machine = manager.machine
local space = machine.devices[":maincpu"].spaces["program"]
local fA = machine.ioport.ports[":edge:joy:JOY1"].fields["P1 A"]
local fRight = machine.ioport.ports[":edge:joy:JOY1"].fields["P1 Right"]
local fStart = machine.ioport.ports[":edge:joy:START"].fields["1 Player Start"]
local fCoin = machine.ioport.ports[":AUDIO_COIN"].fields["Coin 1"]

local sched = {}
local function ev(f, fld)
    sched[f] = sched[f] or {}
    table.insert(sched[f], fld)
end
ev(1150, fCoin)
ev(1200, fStart)
for f = 1300, LIMIT, 30 do ev(f, fA) end
for f = 1420, LIMIT, 180 do ev(f, fRight) end

local held = {}
local frame = 0
local logf = io.open("/tmp/mame-inmatch.txt", "w")
emu.register_frame_done(function()
    frame = frame + 1
    for i = #held, 1, -1 do
        if frame > held[i].until_frame then
            held[i].field:set_value(0)
            table.remove(held, i)
        end
    end
    if sched[frame] then
        for _, fld in ipairs(sched[frame]) do
            fld:set_value(1)
            table.insert(held, { field = fld, until_frame = frame + 3 })
        end
    end
    if frame % 30 == 0 then
        logf:write(string.format("%d %02x\n", frame, space:read_u8(0x10A786)))
    end
    if frame >= LIMIT then
        logf:close()
        machine:exit()
    end
end)
