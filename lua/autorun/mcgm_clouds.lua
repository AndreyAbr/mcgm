-- mcgm_clouds.lua
-- Volumetric 3D Minecraft-style blocky pixel clouds for Garry's Mod.
-- Uses a single static cached periodic IMesh (1 draw call/frame, zero rebuilds while moving)
-- and continuous radial smoothstep fade via $basetexturetransform centered on EyePos().
-- Activates ONLY on maps registered via lua/mcgm_clouds/<map>.lua (zero effect on non-MC maps).

if SERVER then
    AddCSLuaFile()
    return
end

local VERSION = 4
if _G.MCGM_CLOUDS and (_G.MCGM_CLOUDS.Version or 0) >= VERSION and _G.MCGM_CLOUDS._Loaded then
    return
end

-- -1 = map default, 0 = off, 1 = static (low-spec friendly), 2 = animated drift
local cvar_clouds = CreateClientConVar("mcgm_clouds_mode", "-1", true, false, "MCGM 3D clouds: -1=map default, 0=off, 1=static, 2=animated")
local cvar_height_off = CreateClientConVar("mcgm_clouds_height_offset", "0", true, false, "Vertical offset (HU) for MCGM 3D cloud layer")
local cv_clouds = cvar_clouds:GetInt()
local cv_height_off = cvar_height_off:GetFloat()
cvars.AddChangeCallback("mcgm_clouds_mode", function(_, _, n) cv_clouds = tonumber(n) or -1 end, "MCGM_CloudsCache")
cvars.AddChangeCallback("mcgm_clouds_height_offset", function(_, _, n) cv_height_off = tonumber(n) or 0 end, "MCGM_CloudsCache")

local prev = _G.MCGM_CLOUDS
local CLOUDS = {
    Version = VERSION,
    _Loaded = true,
    Maps = (prev and prev.Maps) or {},
    ActiveMap = nil,
    _CheckedMap = nil,
    Mesh = nil,
    MeshHalfWorld = 0,
    _MeshS = nil,
    _MeshHalfCells = nil,
    _MeshR = nil,
    _MeshG = nil,
    _MeshB = nil,
    _MeshAlpha = nil,
    _MeshSmooth = nil,
}
if prev and prev.Mesh and prev.Mesh.Destroy then
    prev.Mesh:Destroy()
end
_G.MCGM_CLOUDS = CLOUDS

-- Smooth radial alpha fade mask (RGB=255, radial smoothstep alpha=1->0)
-- $nofog = 1 prevents double-fogging on top of the radial fade mask.
local CLOUD_MAT_SMOOTH = CreateMaterial("mcgm_volumetric_clouds_v4", "UnlitGeneric", {
    ["$basetexture"] = "skybox/mcgm_cloud_fade",
    ["$vertexcolor"] = 1,
    ["$vertexalpha"] = 1,
    ["$translucent"] = 1,
    ["$nocull"] = 0,
    ["$nofog"] = 1,
})

local CLOUD_MAT_FLAT = CreateMaterial("mcgm_volumetric_clouds_v4_flat", "UnlitGeneric", {
    ["$basetexture"] = "color/white",
    ["$vertexcolor"] = 1,
    ["$vertexalpha"] = 1,
    ["$translucent"] = 1,
    ["$nocull"] = 0,
    ["$nofog"] = 1,
})

function _G.MCGM_RegisterCloudMap(mapName, data)
    if not isstring(mapName) or not istable(data) then return end
    local key = string.lower(mapName)
    data._modeLower = string.lower(tostring(data.mode or "animated"))
    CLOUDS.Maps[key] = data
    if CLOUDS._CheckedMap == key then
        CLOUDS._CheckedMap = nil
    end
    if string.lower(game.GetMap() or "") == key then
        CLOUDS.ActiveMap = data
    end
end

local function LoadCurrentCloudConfig()
    local curMap = string.lower(game.GetMap() or "")
    if curMap == "" then
        CLOUDS.ActiveMap = nil
        return nil
    end
    if CLOUDS.Maps[curMap] then
        CLOUDS.ActiveMap = CLOUDS.Maps[curMap]
        CLOUDS._CheckedMap = curMap
        return CLOUDS.ActiveMap
    end
    if CLOUDS._CheckedMap == curMap then
        return nil
    end
    CLOUDS._CheckedMap = curMap
    local path = "mcgm_clouds/" .. curMap .. ".lua"
    if file.Exists(path, "LUA") then
        include(path)
        if CLOUDS.Maps[curMap] then
            CLOUDS.ActiveMap = CLOUDS.Maps[curMap]
            return CLOUDS.ActiveMap
        end
    end
    CLOUDS.ActiveMap = nil
    return nil
end

LoadCurrentCloudConfig()

hook.Add("InitPostEntity", "MCGM_CloudsMapInit", function()
    CLOUDS._CheckedMap = nil
    LoadCurrentCloudConfig()
end)

local function ResolveCloudMode(cfg)
    if not cfg then return 0 end
    if cv_clouds == 0 or cv_clouds == 1 or cv_clouds == 2 then
        return cv_clouds
    end
    local def = cfg._modeLower
    if not def then
        def = string.lower(tostring(cfg.mode or "animated"))
        cfg._modeLower = def
    end
    if def == "off" or def == "none" then return 0 end
    if def == "static" then return 1 end
    return 2
end

-- Deterministic Minecraft-like blocky cloud bitmap (16x16 seamless tile)
local TILE_N = 16
local CLOUD_GRID = {
    "0011100000110000",
    "0111110001111000",
    "0111100000111000",
    "0011000000000000",
    "0000001111000000",
    "0000011111100001",
    "1000011111000011",
    "1100001110000011",
    "0000000000000000",
    "0011100001111000",
    "0111110011111100",
    "0111111011111000",
    "0011110001110000",
    "0000000000000000",
    "0000111000001100",
    "0001111100011100",
}

local function IsCloudCell(gx, gy)
    local x = ((gx % TILE_N) + TILE_N) % TILE_N + 1
    local y = ((gy % TILE_N) + TILE_N) % TILE_N + 1
    local row = CLOUD_GRID[y]
    return row and string.byte(row, x) == 49
end

local function AddVertex(v, r, g, b, alpha, invTileWorld)
    mesh.Position(v)
    mesh.Color(r, g, b, alpha)
    mesh.TexCoord(0, v.x * invTileWorld, v.y * invTileWorld)
    mesh.AdvanceVertex()
end

local NIGHT_TOP = { 78, 92, 128 }
local DAY_TOP = { 255, 255, 255 }
local NIGHT_SIDEX = { 64, 76, 108 }
local DAY_SIDEX = { 228, 236, 246 }
local NIGHT_SIDEY = { 58, 70, 100 }
local DAY_SIDEY = { 216, 226, 240 }
local NIGHT_BOT = { 46, 56, 82 }
local DAY_BOT = { 194, 206, 224 }

local function ResolveCloudColors(cfg)
    local isNight = cfg.is_night == true
    local cTop = cfg.cloud_top or (isNight and NIGHT_TOP or DAY_TOP)
    local cSideX = cfg.cloud_side_x or (isNight and NIGHT_SIDEX or DAY_SIDEX)
    local cSideY = cfg.cloud_side_y or (isNight and NIGHT_SIDEY or DAY_SIDEY)
    local cBot = cfg.cloud_bot or (isNight and NIGHT_BOT or DAY_BOT)
    local alpha = tonumber(cfg.cloud_alpha) or (isNight and 185 or 218)
    return cTop, cSideX, cSideY, cBot, alpha
end

local function BuildCloudMesh(cellSize, thickness, halfCells, cfg, mat)
    local quads = {}
    local cTop, cSideX, cSideY, cBot, alpha = ResolveCloudColors(cfg)
    local rTop, gTop, bTop = cTop[1], cTop[2], cTop[3]
    local rSideX, gSideX, bSideX = cSideX[1], cSideX[2], cSideX[3]
    local rSideY, gSideY, bSideY = cSideY[1], cSideY[2], cSideY[3]
    local rBot, gBot, bBot = cBot[1], cBot[2], cBot[3]

    for gy = -halfCells, halfCells - 1 do
        for gx = -halfCells, halfCells - 1 do
            if IsCloudCell(gx, gy) then
                local x0 = gx * cellSize
                local x1 = (gx + 1) * cellSize
                local y0 = gy * cellSize
                local y1 = (gy + 1) * cellSize
                local z0 = 0
                local z1 = thickness

                -- Top (+Z)
                quads[#quads + 1] = {
                    Vector(x0, y0, z1), Vector(x0, y1, z1), Vector(x1, y1, z1), Vector(x1, y0, z1),
                    rTop, gTop, bTop, alpha
                }
                -- Bottom (-Z)
                quads[#quads + 1] = {
                    Vector(x0, y0, z0), Vector(x1, y0, z0), Vector(x1, y1, z0), Vector(x0, y1, z0),
                    rBot, gBot, bBot, alpha
                }
                -- Exposed side faces only (internal cloud faces culled for max FPS)
                if not IsCloudCell(gx + 1, gy) then
                    quads[#quads + 1] = {
                        Vector(x1, y0, z0), Vector(x1, y0, z1), Vector(x1, y1, z1), Vector(x1, y1, z0),
                        rSideX, gSideX, bSideX, alpha
                    }
                end
                if not IsCloudCell(gx - 1, gy) then
                    quads[#quads + 1] = {
                        Vector(x0, y1, z0), Vector(x0, y1, z1), Vector(x0, y0, z1), Vector(x0, y0, z0),
                        rSideX, gSideX, bSideX, alpha
                    }
                end
                if not IsCloudCell(gx, gy + 1) then
                    quads[#quads + 1] = {
                        Vector(x1, y1, z0), Vector(x1, y1, z1), Vector(x0, y1, z1), Vector(x0, y1, z0),
                        rSideY, gSideY, bSideY, alpha
                    }
                end
                if not IsCloudCell(gx, gy - 1) then
                    quads[#quads + 1] = {
                        Vector(x0, y0, z0), Vector(x0, y0, z1), Vector(x1, y0, z1), Vector(x1, y0, z0),
                        rSideY, gSideY, bSideY, alpha
                    }
                end
            end
        end
    end

    local tileWorld = TILE_N * cellSize
    local invTileWorld = 1.0 / tileWorld
    local m = Mesh(mat)
    mesh.Begin(m, MATERIAL_QUADS, #quads)
    for i = 1, #quads do
        local q = quads[i]
        AddVertex(q[1], q[5], q[6], q[7], q[8], invTileWorld)
        AddVertex(q[2], q[5], q[6], q[7], q[8], invTileWorld)
        AddVertex(q[3], q[5], q[6], q[7], q[8], invTileWorld)
        AddVertex(q[4], q[5], q[6], q[7], q[8], invTileWorld)
    end
    mesh.End()
    return m, halfCells * cellSize
end

local _cloudMatrix = Matrix()
local _cloudTrans = Vector(0, 0, 0)
local _uvMatrix = Matrix()
local _uvTrans = Vector(0, 0, 0)
local _uvScale = Vector(1, 1, 1)

hook.Add("PostDrawTranslucentRenderables", "MCGM_VolumetricCloudsRender", function(bDrawingDepth, bDrawingSkybox)
    if bDrawingDepth or bDrawingSkybox then return end
    local cfg = CLOUDS.ActiveMap or LoadCurrentCloudConfig()
    if not cfg then return end
    local mode = ResolveCloudMode(cfg)
    if mode == 0 then return end

    local S = tonumber(cfg.scale) or 39.37
    local cellSize = 12.0 * S -- Authentic Minecraft cloud pixel = 12 blocks
    local thickness = 4.0 * S -- Authentic Minecraft cloud height = 4 blocks
    local tileWorld = TILE_N * cellSize
    local halfCells = (mode == 1) and 16 or 24
    local useSmooth = cfg.smooth_fade ~= false
    local mat = useSmooth and CLOUD_MAT_SMOOTH or CLOUD_MAT_FLAT

    local isNight = cfg.is_night == true
    local cTop = cfg.cloud_top or (isNight and NIGHT_TOP or DAY_TOP)
    local cR, cG, cB = cTop[1], cTop[2], cTop[3]
    local cAlpha = tonumber(cfg.cloud_alpha) or 0
    if not CLOUDS.Mesh
        or CLOUDS._MeshS ~= S
        or CLOUDS._MeshHalfCells ~= halfCells
        or CLOUDS._MeshR ~= cR
        or CLOUDS._MeshG ~= cG
        or CLOUDS._MeshB ~= cB
        or CLOUDS._MeshAlpha ~= cAlpha
        or CLOUDS._MeshSmooth ~= useSmooth
    then
        if CLOUDS.Mesh and CLOUDS.Mesh.Destroy then
            CLOUDS.Mesh:Destroy()
        end
        CLOUDS.Mesh, CLOUDS.MeshHalfWorld = BuildCloudMesh(cellSize, thickness, halfCells, cfg, mat)
        CLOUDS._MeshS = S
        CLOUDS._MeshHalfCells = halfCells
        CLOUDS._MeshR = cR
        CLOUDS._MeshG = cG
        CLOUDS._MeshB = cB
        CLOUDS._MeshAlpha = cAlpha
        CLOUDS._MeshSmooth = useSmooth
    end

    local eye = EyePos()
    local drift = (mode == 2) and ((CurTime() * (0.45 * S)) % tileWorld) or 0
    -- Wrap mesh origin by full tileWorld period so world-space pattern is continuous with zero rebuilds
    local baseX = math.floor((eye.x + drift) / tileWorld + 0.5) * tileWorld - drift
    local baseY = math.floor(eye.y / tileWorld + 0.5) * tileWorld
    local cloudZ = (tonumber(cfg.cloud_z) or 2800) + cv_height_off

    if useSmooth then
        local dz = math.abs(cloudZ - eye.z)
        local safeFar = math.max(2400, (tonumber(cfg.farz) or 12000) * 0.90)
        local maxHoriz = math.sqrt(math.max(900 * 900, safeFar * safeFar - dz * dz))
        local meshLimit = math.max(1200, (CLOUDS.MeshHalfWorld - tileWorld * 0.5) * 0.98)
        local cloudRadius = math.min(tonumber(cfg.cloud_fade_end) or 9000, maxHoriz * 0.94, meshLimit)
        local invSpan = 1.0 / (2.0 * cloudRadius)
        local k = tileWorld * invSpan
        local tx = 0.5 + (baseX - eye.x) * invSpan
        local ty = 0.5 + (baseY - eye.y) * invSpan

        _uvMatrix:Identity()
        _uvTrans:SetUnpacked(tx, ty, 0)
        _uvMatrix:Translate(_uvTrans)
        _uvScale:SetUnpacked(k, k, 1)
        _uvMatrix:Scale(_uvScale)
        mat:SetMatrix("$basetexturetransform", _uvMatrix)
    end

    _cloudTrans:SetUnpacked(baseX, baseY, cloudZ)
    _cloudMatrix:Identity()
    _cloudMatrix:SetTranslation(_cloudTrans)

    render.SetMaterial(mat)
    cam.PushModelMatrix(_cloudMatrix)
    CLOUDS.Mesh:Draw()
    cam.PopModelMatrix()
end)

hook.Add("ShutDown", "MCGM_VolumetricCloudsCleanup", function()
    CLOUDS._CheckedMap = nil
    CLOUDS.ActiveMap = nil
    if CLOUDS.Mesh and CLOUDS.Mesh.Destroy then
        CLOUDS.Mesh:Destroy()
        CLOUDS.Mesh = nil
    end
end)
