-- mcgm_atmosphere.lua
-- Per-map atmospheric fog, skybox guard, and diagnostics for MCGM exported maps.
-- Activates ONLY on maps registered via lua/mcgm_atmosphere/<map>.lua (zero effect on standard GMod maps).

if SERVER then
    AddCSLuaFile()
    return
end

local VERSION = 3
if _G.MCGM_ATMOSPHERE and (_G.MCGM_ATMOSPHERE.Version or 0) >= VERSION and _G.MCGM_ATMOSPHERE._Loaded then
    return
end

-- -1 = map default (coordinated env_fog_controller + GLua)
--  0 = off (MATERIAL_FOG_NONE)
--  1 = forced on (uses map fog params or ConVar overrides)
--  2 = native env_fog_controller only (GLua SetupWorldFog/SetupSkyboxFog yield)
--  3 = GLua SetupWorldFog forced on
local cvar_fog = CreateClientConVar("mcgm_fog_mode", "-1", true, false, "MCGM atmospheric fog: -1=map default, 0=off, 1=on, 2=native env_fog_controller only, 3=GLua SetupWorldFog")
local cvar_fog_start = CreateClientConVar("mcgm_fog_start", "-1", false, false, "Temporary override for MCGM fog start (HU), -1=map default")
local cvar_fog_end = CreateClientConVar("mcgm_fog_end", "-1", false, false, "Temporary override for MCGM fog end (HU), -1=map default")
local cvar_fog_density = CreateClientConVar("mcgm_fog_density", "-1", false, false, "Temporary override for MCGM fog max density (0..1), -1=map default")
local cvar_sky_guard = CreateClientConVar("mcgm_skybox_guard", "1", true, false, "Protect MCGM skybox from third-party sv_skyname/env_skypaint overrides (1=on, 0=off)")

local prev = _G.MCGM_ATMOSPHERE
local ATMO = {
    Version = VERSION,
    _Loaded = true,
    Maps = (prev and prev.Maps) or {},
    ActiveMap = nil,
    _CheckedMap = nil,
    SkyMats = {},
    SkyMatSets = {},
    _CaveBlend = 0,
    _CaveBlendFrame = -1,
    _FogFrame = -1,
    _FogEnabled = nil,
    _FogCfg = nil,
    _FogMode = nil,
    _RuntimeWater = false,
}
_G.MCGM_ATMOSPHERE = ATMO

local cvar_sv_skyname = GetConVar("sv_skyname")
local DEFAULT_FOG_COLOR = { 188, 214, 255 }

local _hasSkyboxEditor = false
local _hasEnvSkypaint = false
local _nextEntSync = 0

local function SyncAtmosphereEntities()
    _hasSkyboxEditor = #ents.FindByClass("sent_skybox_editor") > 0
    _hasEnvSkypaint = #ents.FindByClass("env_skypaint") > 0
    _nextEntSync = CurTime() + 1.0
end

hook.Add("OnEntityCreated", "MCGM_AtmoEntTrackAdd", function(ent)
    if not IsValid(ent) then return end
    local cls = ent:GetClass()
    if cls == "sent_skybox_editor" then
        _hasSkyboxEditor = true
    elseif cls == "env_skypaint" then
        _hasEnvSkypaint = true
    end
end)

hook.Add("EntityRemoved", "MCGM_AtmoEntTrackRemove", function(ent)
    if not IsValid(ent) then return end
    local cls = ent:GetClass()
    if cls == "sent_skybox_editor" or cls == "env_skypaint" then
        _nextEntSync = 0
    end
end)

function _G.MCGM_RegisterAtmosphereMap(mapName, data)
    if not isstring(mapName) or not istable(data) then return end
    local key = string.lower(mapName)
    ATMO.Maps[key] = data
    if ATMO._CheckedMap == key then
        ATMO._CheckedMap = nil
    end
    if string.lower(game.GetMap() or "") == key then
        ATMO.ActiveMap = data
    end
end

local function LoadCurrentAtmosphereConfig()
    local curMap = string.lower(game.GetMap() or "")
    if curMap == "" then
        ATMO.ActiveMap = nil
        return nil
    end
    if ATMO.Maps[curMap] then
        ATMO.ActiveMap = ATMO.Maps[curMap]
        ATMO._CheckedMap = curMap
        return ATMO.ActiveMap
    end
    if ATMO._CheckedMap == curMap then
        return nil
    end
    ATMO._CheckedMap = curMap
    local path = "mcgm_atmosphere/" .. curMap .. ".lua"
    if file.Exists(path, "LUA") then
        include(path)
        if ATMO.Maps[curMap] then
            ATMO.ActiveMap = ATMO.Maps[curMap]
            return ATMO.ActiveMap
        end
    end
    ATMO.ActiveMap = nil
    return nil
end

LoadCurrentAtmosphereConfig()

hook.Add("InitPostEntity", "MCGM_AtmoMapInit", function()
    ATMO._CheckedMap = nil
    ATMO._CaveBlendFrame = -1
    ATMO._FogFrame = -1
    SyncAtmosphereEntities()
    LoadCurrentAtmosphereConfig()
end)

hook.Add("ShutDown", "MCGM_AtmoMapReset", function()
    ATMO._CheckedMap = nil
    ATMO.ActiveMap = nil
    ATMO._CaveBlendFrame = -1
    ATMO._FogFrame = -1
end)

local function SampleSkyRoofZ(cfg, x, y)
    local sr = cfg and cfg.sky_roof
    if not sr or not sr.h then return nil end
    local cell = tonumber(sr.cell) or 157.48
    local nx = tonumber(sr.nx) or 0
    local ny = tonumber(sr.ny) or 0
    if nx <= 0 or ny <= 0 or cell <= 0 then return nil end
    local ix = math.Clamp(math.floor((x - (tonumber(sr.ox) or 0)) / cell), 0, nx - 1)
    local iy = math.Clamp(math.floor((y - (tonumber(sr.oy) or 0)) / cell), 0, ny - 1)
    return sr.h[iy * nx + ix + 1]
end

local function UpdateCaveBlend(cfg)
    local fn = FrameNumber()
    if ATMO._CaveBlendFrame == fn then
        return ATMO._CaveBlend or 0
    end
    ATMO._CaveBlendFrame = fn

    local ply = LocalPlayer()
    if not IsValid(ply) then
        ATMO._CaveBlend = 0
        return 0
    end
    local eye = ply:EyePos()
    local roofZ = SampleSkyRoofZ(cfg, eye.x, eye.y)
    local target = 0
    if roofZ and roofZ > -90000 and eye.z < roofZ - 160 then
        target = math.Clamp((roofZ - 160 - eye.z) / 240, 0, 1)
    end
    local dt = math.Clamp(FrameTime() * 3.5, 0.01, 1.0)
    ATMO._CaveBlend = Lerp(dt, ATMO._CaveBlend or 0, target)
    return ATMO._CaveBlend
end

local function ResolveFogParams(cfg, mode)
    if mode == "water" then
        return 60, 950, 0.92, 28, 72, 128
    end
    local startDist = tonumber(cfg.fog_start) or 3500
    local endDist = tonumber(cfg.fog_end) or 8500
    local maxDens = tonumber(cfg.fog_max_density) or 1.0

    local ovStart = cvar_fog_start:GetFloat()
    local ovEnd = cvar_fog_end:GetFloat()
    local ovDens = cvar_fog_density:GetFloat()
    if ovStart >= 0 then startDist = ovStart end
    if ovEnd > 0 then endDist = ovEnd end
    if ovDens >= 0 then maxDens = math.Clamp(ovDens, 0, 1) end
    if endDist <= startDist + 10 then endDist = startDist + 10 end

    local col = cfg.fog_color or DEFAULT_FOG_COLOR
    local r, g, b = col[1] or 188, col[2] or 214, col[3] or 255
    local cb = UpdateCaveBlend(cfg)
    if cb > 0.005 then
        startDist = Lerp(cb, startDist, math.min(startDist, 400))
        endDist = Lerp(cb, endDist, math.min(endDist, 2400))
        maxDens = Lerp(cb, maxDens, math.max(maxDens, 0.96))
        r = Lerp(cb, r, 18)
        g = Lerp(cb, g, 20)
        b = Lerp(cb, b, 26)
    end
    return startDist, endDist, maxDens, r, g, b
end

local function ResolveActiveFog()
    local fn = FrameNumber()
    if ATMO._FogFrame == fn then
        return ATMO._FogEnabled, ATMO._FogCfg, ATMO._FogMode
    end
    ATMO._FogFrame = fn

    local cfg = ATMO.ActiveMap or LoadCurrentAtmosphereConfig()
    if not cfg then
        ATMO._RuntimeWater = false
        ATMO._FogEnabled, ATMO._FogCfg, ATMO._FogMode = nil, nil, nil
        return nil
    end

    local ply = LocalPlayer()
    if IsValid(ply) and ply:WaterLevel() >= 3 then
        -- Preserve native Source underwater fog
        ATMO._RuntimeWater = false
        ATMO._FogEnabled, ATMO._FogCfg, ATMO._FogMode = nil, nil, nil
        return nil
    end
    if IsValid(ply) and _G.MCGM_PHYSICS and _G.MCGM_PHYSICS.IsEyesInWater and _G.MCGM_PHYSICS.IsEyesInWater(ply) then
        ATMO._RuntimeWater = true
        ATMO._FogEnabled, ATMO._FogCfg, ATMO._FogMode = true, cfg, "water"
        return true, cfg, "water"
    end
    ATMO._RuntimeWater = false

    local cv = cvar_fog:GetInt()
    if cv == 2 then
        -- Native env_fog_controller only (A/B diagnostic mode)
        ATMO._FogEnabled, ATMO._FogCfg, ATMO._FogMode = nil, nil, nil
        return nil
    end
    local enabled = (cv == 0) and false or ((cv == 1 or cv == 3) and true or (cfg.enabled == true))
    ATMO._FogEnabled, ATMO._FogCfg, ATMO._FogMode = enabled, cfg, "normal"
    return enabled, cfg, "normal"
end

hook.Add("SetupWorldFog", "MCGM_AtmosphericWorldFog", function()
    local enabled, cfg, mode = ResolveActiveFog()
    if enabled == nil then return end

    if not enabled then
        render.FogMode(MATERIAL_FOG_NONE)
        return true
    end

    local fStart, fEnd, fDens, r, g, b = ResolveFogParams(cfg, mode)
    render.FogMode(MATERIAL_FOG_LINEAR)
    render.FogStart(fStart)
    render.FogEnd(fEnd)
    render.FogMaxDensity(fDens)
    render.FogColor(r, g, b)
    return true
end)

hook.Add("SetupSkyboxFog", "MCGM_AtmosphericSkyboxFog", function(skyboxScale)
    local enabled, cfg, mode = ResolveActiveFog()
    if enabled == nil then return end

    if not enabled then
        render.FogMode(MATERIAL_FOG_NONE)
        return true
    end

    local s = tonumber(skyboxScale) or 1
    local fStart, fEnd, fDens, r, g, b = ResolveFogParams(cfg, mode)
    render.FogMode(MATERIAL_FOG_LINEAR)
    render.FogStart(fStart * s)
    render.FogEnd(fEnd * s)
    render.FogMaxDensity(fDens)
    render.FogColor(r, g, b)
    return true
end)

-- Source skybox face geometry in world coordinates centered on camera (0,0,0), pre-scaled by 256.
-- Face orientation matches Source's +X=ft, -X=bk, +Y=lf, -Y=rt, +Z=up, -Z=dn convention.
local S_SKY = 256
local E = 1.004 * S_SKY
local SKY_FACES = {
    { "ft", Vector(S_SKY, E, E),   Vector(S_SKY, -E, E),  Vector(S_SKY, -E, -E), Vector(S_SKY, E, -E) },
    { "bk", Vector(-S_SKY, -E, E), Vector(-S_SKY, E, E),  Vector(-S_SKY, E, -E), Vector(-S_SKY, -E, -E) },
    { "lf", Vector(-E, S_SKY, E),  Vector(E, S_SKY, E),   Vector(E, S_SKY, -E),  Vector(-E, S_SKY, -E) },
    { "rt", Vector(E, -S_SKY, E),  Vector(-E, -S_SKY, E), Vector(-E, -S_SKY, -E), Vector(E, -S_SKY, -E) },
    { "up", Vector(-E, E, S_SKY),  Vector(-E, -E, S_SKY), Vector(E, -E, S_SKY),  Vector(E, E, S_SKY) },
    { "dn", Vector(E, E, -S_SKY),  Vector(E, -E, -S_SKY), Vector(-E, -E, -S_SKY), Vector(-E, E, -S_SKY) },
}

local function GetSkyboxFaceMaterials(skyName)
    local set = ATMO.SkyMatSets[skyName]
    if set then return set end
    set = {}
    for i = 1, #SKY_FACES do
        local suffix = SKY_FACES[i][1]
        local key = skyName .. suffix
        local mat = ATMO.SkyMats[key]
        if mat == nil then
            mat = CreateMaterial("mcgm_skyguard_" .. key, "UnlitGeneric", {
                ["$basetexture"] = "skybox/" .. key,
                ["$nofog"] = 1,
                ["$ignorez"] = 1,
            })
            ATMO.SkyMats[key] = mat
        end
        set[i] = mat
    end
    ATMO.SkyMatSets[skyName] = set
    return set
end

local function ShouldRunSkyboxGuard(cfg)
    if not cfg or not isstring(cfg.skyname) or cfg.skyname == "" then return false end
    if cvar_sky_guard:GetInt() <= 0 then return false end
    if CurTime() >= _nextEntSync then
        SyncAtmosphereEntities()
    end
    -- Respect explicit user Skybox Editor tool entities if placed
    if _hasSkyboxEditor then return false end

    if not cvar_sv_skyname then
        cvar_sv_skyname = GetConVar("sv_skyname")
    end
    local actualSky = cvar_sv_skyname and string.lower(cvar_sv_skyname:GetString() or "") or ""
    local expectedSky = cfg._skyLower
    if not expectedSky then
        expectedSky = string.lower(cfg.skyname)
        cfg._skyLower = expectedSky
    end
    if actualSky ~= expectedSky then
        return true
    end
    return _hasEnvSkypaint
end

hook.Add("PostDraw2DSkyBox", "MCGM_SkyboxGuard", function()
    local cfg = ATMO.ActiveMap or LoadCurrentAtmosphereConfig()
    if not cfg then return end
    if ShouldRunSkyboxGuard(cfg) then
        local mats = GetSkyboxFaceMaterials(cfg.skyname)
        cam.Start3D(vector_origin, EyeAngles())
        render.OverrideDepthEnable(true, false)
        render.SuppressEngineLighting(true)
        for i = 1, #SKY_FACES do
            local f = SKY_FACES[i]
            local mat = mats[i]
            if mat then
                render.SetMaterial(mat)
                render.DrawQuad(f[2], f[3], f[4], f[5], color_white)
            end
        end
        render.SuppressEngineLighting(false)
        render.OverrideDepthEnable(false, false)
        cam.End3D()
    end
    local cb = ATMO._CaveBlend or 0
    if cb > 0.05 then
        cam.Start2D()
        surface.SetDrawColor(14, 16, 22, math.floor(255 * math.Clamp(cb, 0, 1)))
        surface.DrawRect(0, 0, ScrW(), ScrH())
        cam.End2D()
    end
end)

hook.Add("HUDPaint", "MCGM_RuntimeWaterTint", function()
    if ATMO._RuntimeWater then
        surface.SetDrawColor(24, 68, 124, 88)
        surface.DrawRect(0, 0, ScrW(), ScrH())
    end
end)

local function CollectHookNames(eventName)
    local tbl = hook.GetTable()[eventName]
    if not istable(tbl) then return {} end
    local out = {}
    for k, _ in pairs(tbl) do
        out[#out + 1] = tostring(k)
    end
    table.sort(out)
    return out
end

function _G.MCGM_BuildFogDebugReport()
    local cfg = ATMO.ActiveMap or LoadCurrentAtmosphereConfig()
    local cloudCfg = _G.MCGM_CLOUDS and _G.MCGM_CLOUDS.ActiveMap or nil
    local curMap = game.GetMap() or ""
    local svSky = GetConVar("sv_skyname") and GetConVar("sv_skyname"):GetString() or "<unknown>"
    local skyPaintCount = #ents.FindByClass("env_skypaint")
    local fogCtrlCount = #ents.FindByClass("env_fog_controller")
    local guardActive = cfg and ShouldRunSkyboxGuard(cfg) or false

    local lines = {}
    local function add(s) lines[#lines + 1] = s end

    add("=== MCGM FOG & ATMOSPHERE DEBUG ===")
    add("Map: " .. curMap)
    add("MCGM_ATMOSPHERE Version: " .. tostring(ATMO.Version))
    add("MCGM_CLOUDS Version: " .. tostring(_G.MCGM_CLOUDS and _G.MCGM_CLOUDS.Version or "none"))
    if not cfg then
        add("Atmosphere Config: NONE (not an MCGM atmosphere map)")
    else
        local fStart, fEnd, fDens, r, g, b = ResolveFogParams(cfg)
        local cvMode = cvar_fog:GetInt()
        local modeLabel = (cvMode == 0 and "OFF (cvar)")
            or (cvMode == 2 and "NATIVE env_fog_controller ONLY (cvar=2)")
            or (cvMode == 3 and "GLua SetupWorldFog FORCED (cvar=3)")
            or (cvMode == 1 and "ON (cvar=1)")
            or (cfg.enabled and "ON (map default)" or "OFF (map default)")
        add("Lighting Style: " .. tostring(cfg.lighting_style or "unknown"))
        add("Expected Skyname: " .. tostring(cfg.skyname or "unknown"))
        add("Actual sv_skyname: " .. svSky)
        add("Skybox Guard: " .. (guardActive and "ACTIVE (overriding third-party sky)" or "STANDBY"))
        add("Atmosphere Mode: " .. modeLabel)
        add(string.format("Fog Start/End/Density: %d / %d / %.2f", fStart, fEnd, fDens))
        add(string.format("Fog Color: %d %d %d", r, g, b))
        add("FarZ: " .. tostring(cfg.farz or "unknown"))
        add("View Distance (blocks): " .. tostring(cfg.view_distance_blocks or "unknown"))
        add(string.format("Foliage Fade (HU): %s..%s", tostring(cfg.foliage_fade_min or "?"), tostring(cfg.foliage_fade_max or "?")))
    end

    if cloudCfg then
        add(string.format("Clouds: mode=%s is_night=%s cloud_z=%.1f fade_end=%.1f smooth=%s",
            tostring(cloudCfg.mode), tostring(cloudCfg.is_night), tonumber(cloudCfg.cloud_z) or 0,
            tonumber(cloudCfg.cloud_fade_end) or 0, tostring(cloudCfg.smooth_fade)))
    else
        add("Clouds: NONE")
    end

    add(string.format("Entities: env_fog_controller=%d, env_skypaint=%d", fogCtrlCount, skyPaintCount))
    local worldFogHooks = CollectHookNames("SetupWorldFog")
    local skyFogHooks = CollectHookNames("SetupSkyboxFog")
    local sky2DHooks = CollectHookNames("PostDraw2DSkyBox")
    add("Hook SetupWorldFog: " .. table.concat(worldFogHooks, ", "))
    add("Hook SetupSkyboxFog: " .. table.concat(skyFogHooks, ", "))
    add("Hook PostDraw2DSkyBox: " .. table.concat(sky2DHooks, ", "))

    local conflicts = {}
    if cfg and isstring(cfg.skyname) and cfg.skyname ~= "" and string.lower(svSky) ~= string.lower(cfg.skyname) then
        conflicts[#conflicts + 1] = "sv_skyname overridden to '" .. svSky .. "' (expected '" .. cfg.skyname .. "')"
    end
    if skyPaintCount > 0 then
        conflicts[#conflicts + 1] = "env_skypaint entity present (" .. skyPaintCount .. ")"
    end
    for _, h in ipairs(worldFogHooks) do
        if h ~= "MCGM_AtmosphericWorldFog" then
            conflicts[#conflicts + 1] = "Third-party SetupWorldFog hook: " .. h
        end
    end
    for _, h in ipairs(skyFogHooks) do
        if h ~= "MCGM_AtmosphericSkyboxFog" then
            conflicts[#conflicts + 1] = "Third-party SetupSkyboxFog hook: " .. h
        end
    end
    if #conflicts == 0 then
        add("Conflicts: NONE")
    else
        add("Conflicts:")
        for _, c in ipairs(conflicts) do
            add("  - " .. c)
        end
    end
    return table.concat(lines, "\n")
end

concommand.Add("mcgm_fog_debug", function()
    print(_G.MCGM_BuildFogDebugReport())
end)
