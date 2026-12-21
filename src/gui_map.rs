//! Native Win32 Interactive 2D World Map Window, `.mcgmproj` Project Dialogs,
//! and v2.7 Studio (Visuals, Block Filters, Spawn, Optimization & Report).

use crate::anvil::WorldCoords;
use crate::block_catalog::format_filter_summary;
use crate::filter::BlockFilterConfig;
use crate::gui::{compute_child_window_placement, UiLang};
use crate::project::{
    load_recent_projects, push_recent_project, recent_projects_file_path, McgmProject,
    PROJECT_EXTENSION,
};
use crate::spawn::{SpawnConfig, SpawnMode};
use crate::terrain::TerrainMode;
use crate::world_map::{
    MapViewport, SelectionHandle, WorldMapEngine, DEFAULT_MAX_CACHED_TILES, REGION_BLOCKS,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    RedrawWindow, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, Ellipse, EndPaint, FillRect, FrameRect, GetStockObject,
    IntersectClipRect, InvalidateRect, LineTo, MoveToEx, Polygon, RestoreDC, SaveDC,
    ScreenToClient, SelectObject, SetBkColor, SetBkMode, SetStretchBltMode, SetTextColor,
    StretchDIBits, TextOutW, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEFAULT_GUI_FONT,
    DIB_RGB_COLORS, HDC, PAINTSTRUCT, PS_SOLID, SRCCOPY, STRETCH_DELETESCANS, TRANSPARENT,
    WHITE_BRUSH,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{NMHDR, TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_INSERTITEMW, TCN_SELCHANGE};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, ReleaseCapture, SetCapture, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_APP_MAP_TILE_READY: u32 = WM_APP + 41;
const BM_GETCHECK_M: u32 = 0x00F0;
const BM_SETCHECK_M: u32 = 0x00F1;

// Map window control IDs
const MAP_ID_CENTER_PLAYER: i32 = 4101;
const MAP_ID_CENTER_SPAWN: i32 = 4102;
const MAP_ID_SZ_64: i32 = 4103;
const MAP_ID_SZ_128: i32 = 4104;
const MAP_ID_SZ_256: i32 = 4105;
const MAP_ID_SZ_512: i32 = 4106;
const MAP_ID_EDIT_MINY: i32 = 4107;
const MAP_ID_EDIT_MAXY: i32 = 4108;
const MAP_ID_CHK_GRID: i32 = 4109;
const MAP_ID_APPLY: i32 = 4110;

// Map settings dialog control IDs
const ST_TABS: i32 = 4200;
const ST_COMBO_CLOUDS: i32 = 4201;
const ST_EDIT_AO: i32 = 4202;
const ST_EDIT_BRIGHT: i32 = 4203;
const ST_EDIT_SAT: i32 = 4204;
const ST_COMBO_SPAWN: i32 = 4205;
const ST_EDIT_SP_X: i32 = 4206;
const ST_EDIT_SP_Y: i32 = 4207;
const ST_EDIT_SP_Z: i32 = 4208;
const ST_EDIT_SP_YAW: i32 = 4209;
const ST_COMBO_FOG: i32 = 4210;
const ST_COMBO_VIEW_DIST: i32 = 4211;
const ST_CHK_CLOUD_FADE: i32 = 4212;
const ST_LBL_FLT_SUMMARY: i32 = 4230;
const ST_BTN_FLT_OPEN: i32 = 4231;
const ST_BTN_FLT_RESET: i32 = 4232;
const ST_EDIT_CHUNK_SZ: i32 = 4240;
const ST_EDIT_WORKERS: i32 = 4241;
const ST_EDIT_MAX_CONVEX: i32 = 4242;
const ST_CHK_CULL_HIDDEN: i32 = 4243;
const ST_CHK_OPT_GRASS_SNOW: i32 = 4244;
const ST_CHK_OPT_FOLIAGE: i32 = 4245;
const ST_CHK_SEALED_CAVITIES: i32 = 4246;
const ST_COMBO_FOLIAGE_DIST: i32 = 4247;
const ST_COMBO_PROFILE: i32 = 4252;
const ST_COMBO_WATER_MODE: i32 = 4253;
const ST_COMBO_FOLIAGE_QUAL: i32 = 4254;
const ST_EDIT_VERT_CHUNK: i32 = 4255;
const ST_CHK_FULL_HEIGHT: i32 = 4256;
const ST_CHK_SEAL_CUT: i32 = 4257;
const ST_CHK_MULTI_MAP: i32 = 4258;
const ST_COMBO_TERRAIN_MODE: i32 = 4259;
const ST_BTN_APPLY: i32 = 4250;
const ST_BTN_CLOSE: i32 = 4251;

const TERRAIN_MODES: [(TerrainMode, &str, &str); 3] = [
    (TerrainMode::Auto, "Авто", "Auto"),
    (TerrainMode::Brushes, "Браши BSP", "BSP brushes"),
    (TerrainMode::Models, "Только модели", "Models only"),
];

#[derive(Debug, Clone)]
pub struct V27ExtraSettings {
    pub cloud_mode: String,
    pub fog_mode: String,
    pub view_distance_blocks: u32,
    pub cloud_smooth_fade: bool,
    pub ao_strength: f32,
    pub brightness: f32,
    pub saturation: f32,
    pub block_filter: BlockFilterConfig,
    pub spawn: SpawnConfig,
    pub cull_hidden_faces: bool,
    pub optimize_grass_snow: bool,
    pub optimize_distant_foliage: bool,
    pub foliage_distance_blocks: u32,
    pub remove_sealed_cavities: bool,
    pub chunk_size_override: usize,
    pub max_workers_override: usize,
    pub max_convex_override: usize,
    pub current_project_path: Option<PathBuf>,
    pub project_dirty: bool,
    pub optimization_profile: String,
    pub terrain_mode: TerrainMode,
    pub water_mode: String,
    pub vertical_chunk_size: usize,
    pub seal_cut_boundaries: bool,
    pub foliage_quality: String,
    pub full_height: bool,
    pub multi_map: bool,
    pub tile_size: usize,
}

impl Default for V27ExtraSettings {
    fn default() -> Self {
        Self {
            cloud_mode: "animated".to_string(),
            fog_mode: "auto".to_string(),
            view_distance_blocks: 0,
            cloud_smooth_fade: true,
            ao_strength: 1.0,
            brightness: 1.0,
            saturation: 1.0,
            block_filter: BlockFilterConfig::default(),
            spawn: SpawnConfig::default(),
            cull_hidden_faces: true,
            optimize_grass_snow: true,
            optimize_distant_foliage: true,
            foliage_distance_blocks: 0,
            remove_sealed_cavities: false,
            chunk_size_override: 0,
            max_workers_override: 0,
            max_convex_override: 0,
            current_project_path: None,
            project_dirty: false,
            optimization_profile: "auto".to_string(),
            terrain_mode: Default::default(),
            water_mode: "auto".to_string(),
            vertical_chunk_size: 0,
            seal_cut_boundaries: false,
            foliage_quality: "fancy".to_string(),
            full_height: false,
            multi_map: false,
            tile_size: 0,
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_ctrl_text(hwnd: HWND, id: i32) -> String {
    unsafe {
        let ctrl = GetDlgItem(hwnd, id);
        if ctrl.is_null() {
            return String::new();
        }
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(ctrl, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn set_ctrl_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        let ctrl = GetDlgItem(hwnd, id);
        if !ctrl.is_null() {
            let w = to_wide(text);
            SetWindowTextW(ctrl, w.as_ptr());
        }
    }
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

// ============================================================================
// Project File Open / Save Dialogs (.mcgmproj)
// ============================================================================

pub fn pick_project_open_file(owner: HWND, lang: UiLang) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let filter: Vec<u16> = "MCGM project (*.mcgmproj)\0*.mcgmproj\0All files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = to_wide(if lang == UiLang::Ru {
        "Открыть проект"
    } else {
        "Open project"
    });
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST;
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok != 0 {
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let p = PathBuf::from(String::from_utf16_lossy(&file_buf[..end]));
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    None
}

pub fn pick_project_save_file(owner: HWND, lang: UiLang, suggested_name: &str) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let clean = suggested_name.trim();
    let default_name = if clean.is_empty() {
        format!("project.{}", PROJECT_EXTENSION)
    } else if clean.ends_with(".mcgmproj") {
        clean.to_string()
    } else {
        format!("{}.{}", clean, PROJECT_EXTENSION)
    };
    for (i, ch) in default_name.encode_utf16().take(file_buf.len() - 1).enumerate() {
        file_buf[i] = ch;
    }
    let filter: Vec<u16> = "MCGM project (*.mcgmproj)\0*.mcgmproj\0All files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let def_ext = to_wide(PROJECT_EXTENSION);
    let title = to_wide(if lang == UiLang::Ru {
        "Сохранить проект"
    } else {
        "Save project"
    });
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrDefExt = def_ext.as_ptr();
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST;
    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if ok != 0 {
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let p = PathBuf::from(String::from_utf16_lossy(&file_buf[..end]));
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    None
}

pub fn list_recent_projects() -> Vec<PathBuf> {
    recent_projects_file_path()
        .map(|p| load_recent_projects(&p))
        .unwrap_or_default()
}

pub fn record_recent_project(project_path: &Path) {
    if let Some(rec) = recent_projects_file_path() {
        let _ = push_recent_project(&rec, project_path);
    }
}

pub fn save_project_file(proj: &McgmProject, path: &Path) -> Result<(), String> {
    proj.save_to_file(path)?;
    record_recent_project(path);
    Ok(())
}

// ============================================================================
// Interactive 2D World Map Window (Native Win32 GDI)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    PickSpawn,
    None,
    Pan,
    NewSelection,
    ResizeHandle(SelectionHandle),
    MoveSelection,
}

type MapApplyCallback = Box<dyn Fn(WorldCoords, Option<[f64; 3]>) + Send + Sync>;

#[derive(Default)]
struct MapGdiCache {
    mem_dc: isize,
    mem_bmp: isize,
    old_bmp: isize,
    buf_w: i32,
    buf_h: i32,
    bg_bar: isize,
    bg_void: isize,
    plate: isize,
    handle_br: isize,
    spawn_br: isize,
    player_br: isize,
    picked_br: isize,
    sel_pen_outer: isize,
    sel_pen_inner: isize,
    pen_chunk: isize,
    pen_region: isize,
}

impl MapGdiCache {
    unsafe fn ensure_buffer(&mut self, hdc: HDC, w: i32, h: i32) -> HDC {
        if self.mem_dc == 0 {
            self.mem_dc = CreateCompatibleDC(hdc) as isize;
        }
        let mem_dc = self.mem_dc as HDC;
        if self.mem_bmp == 0 || self.buf_w != w || self.buf_h != h {
            if self.mem_bmp != 0 {
                if self.old_bmp != 0 {
                    SelectObject(mem_dc, self.old_bmp as _);
                    self.old_bmp = 0;
                }
                DeleteObject(self.mem_bmp as _);
                self.mem_bmp = 0;
            }
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            self.old_bmp = SelectObject(mem_dc, bmp) as isize;
            self.mem_bmp = bmp as isize;
            self.buf_w = w;
            self.buf_h = h;
        }
        mem_dc
    }

    unsafe fn ensure_tools(&mut self) {
        if self.bg_bar == 0 {
            self.bg_bar = CreateSolidBrush(rgb(240, 240, 240)) as isize;
            self.bg_void = CreateSolidBrush(rgb(48, 62, 76)) as isize;
            self.plate = CreateSolidBrush(rgb(21, 40, 60)) as isize;
            self.handle_br = CreateSolidBrush(rgb(70, 215, 255)) as isize;
            self.spawn_br = CreateSolidBrush(rgb(255, 208, 64)) as isize;
            self.player_br = CreateSolidBrush(rgb(64, 232, 118)) as isize;
            self.picked_br = CreateSolidBrush(rgb(255, 96, 224)) as isize;
            self.sel_pen_outer = CreatePen(PS_SOLID, 5, rgb(9, 43, 75)) as isize;
            self.sel_pen_inner = CreatePen(PS_SOLID, 3, rgb(82, 226, 255)) as isize;
            self.pen_chunk = CreatePen(PS_SOLID, 1, rgb(52, 60, 74)) as isize;
            self.pen_region = CreatePen(PS_SOLID, 1, rgb(92, 112, 146)) as isize;
        }
    }

    fn destroy(&mut self) {
        unsafe {
            if self.mem_dc != 0 {
                if self.old_bmp != 0 {
                    SelectObject(self.mem_dc as HDC, self.old_bmp as _);
                    self.old_bmp = 0;
                }
                if self.mem_bmp != 0 {
                    DeleteObject(self.mem_bmp as _);
                    self.mem_bmp = 0;
                }
                DeleteDC(self.mem_dc as HDC);
                self.mem_dc = 0;
            }
            self.buf_w = 0;
            self.buf_h = 0;
            for h in [
                &mut self.bg_bar,
                &mut self.bg_void,
                &mut self.plate,
                &mut self.handle_br,
                &mut self.spawn_br,
                &mut self.player_br,
                &mut self.picked_br,
                &mut self.sel_pen_outer,
                &mut self.sel_pen_inner,
                &mut self.pen_chunk,
                &mut self.pen_region,
            ] {
                if *h != 0 {
                    DeleteObject(*h as _);
                    *h = 0;
                }
            }
        }
    }
}

impl Drop for MapGdiCache {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct MapWindowState {
    hwnd: isize,
    lang: UiLang,
    scale: f64,
    engine: WorldMapEngine,
    loaded_key: Option<(PathBuf, String)>,
    viewport: MapViewport,
    picked_spawn_mc: Option<[f64; 3]>,
    drag_mode: DragMode,
    drag_start_px: (i32, i32),
    drag_start_world: (i32, i32),
    drag_orig_coords: WorldCoords,
    cursor_world: Option<(i32, i32)>,
    on_apply: Option<MapApplyCallback>,
    gdi: MapGdiCache,
}

static MAP_WND_STATE: OnceLock<Mutex<Option<MapWindowState>>> = OnceLock::new();
static MAP_CLASS_REG: OnceLock<()> = OnceLock::new();

const MAP_TOOLBAR_H: i32 = 38;
const MAP_STATUS_H: i32 = 52;
pub(super) const MAP_FIT: i32 = 4111;
const MAP_PLUS: i32 = 4112;
const MAP_MINUS: i32 = 4113;

static INLINE_MAP: OnceLock<Mutex<Option<MapWindowState>>> = OnceLock::new();

fn map_state(hwnd: HWND) -> &'static OnceLock<Mutex<Option<MapWindowState>>> {
    if unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 & WS_CHILD != 0 {
        &INLINE_MAP
    } else {
        &MAP_WND_STATE
    }
}

fn map_insets(hwnd: HWND) -> (i32, i32) {
    if std::ptr::eq(map_state(hwnd), &INLINE_MAP) { (0, 0) } else { (MAP_TOOLBAR_H, MAP_STATUS_H) }
}

fn map_class() -> (windows_sys::Win32::Foundation::HINSTANCE, Vec<u16>) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let cls_name = to_wide("McgmInteractiveWorldMapClass");
    MAP_CLASS_REG.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(map_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_CROSS),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);
    });

    (hinst, cls_name)
}

pub fn create_preview(parent: HWND, id: i32) -> HWND {
    let (instance, class) = map_class();
    unsafe {
        CreateWindowExW(WS_EX_CLIENTEDGE, class.as_ptr(), std::ptr::null(),
            WS_CHILD | WS_CLIPSIBLINGS, 0, 0, 1, 1, parent, id as _, instance, std::ptr::null())
    }
}

pub fn update_preview(hwnd: HWND, world: &Path, dim: &str, coords: WorldCoords, lang: UiLang, reload: bool, spawn: Option<[f64; 3]>) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc); }
    let Ok(mut guard) = INLINE_MAP.get_or_init(|| Mutex::new(None)).lock() else { return };
    let initial = guard.is_none();
    let st = guard.get_or_insert_with(|| MapWindowState {
        hwnd: hwnd as isize, lang, scale: 39.37,
        engine: WorldMapEngine::new(DEFAULT_MAX_CACHED_TILES),
        loaded_key: None,
        viewport: MapViewport::default(), picked_spawn_mc: None, drag_mode: DragMode::None,
        drag_start_px: (0,0), drag_start_world: (0,0), drag_orig_coords: coords,
        cursor_world: None, on_apply: None, gdi: MapGdiCache::default(),
    });
    st.lang = lang;
    st.picked_spawn_mc = spawn;
    if initial || reload {
        if world.as_os_str().is_empty() {
            st.engine.meta = None;
            st.loaded_key = None;
        } else {
            let key = (world.to_path_buf(), dim.to_string());
            if st.loaded_key.as_ref() != Some(&key) {
                st.engine.meta = None;
                if st.engine.set_world(world, dim).is_ok() {
                    st.loaded_key = Some(key);
                } else {
                    st.loaded_key = None;
                }
            }
        }
    }
    if initial || reload || st.viewport.to_coords() != coords.normalized() {
        st.viewport.set_from_coords(coords);
        st.viewport.fit_selection(rc.right, rc.bottom);
    }
    let enabled = st.engine.meta.is_some();
    drop(guard);
    unsafe {
        EnableWindow(hwnd, enabled as i32);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

pub fn open_world_map_window(
    parent: HWND,
    world_dir: &Path,
    dimension: &str,
    initial_coords: WorldCoords,
    scale: f64,
    lang: UiLang,
    on_apply: impl Fn(WorldCoords, Option<[f64; 3]>) + Send + Sync + 'static,
) -> Result<(), String> {
    let mut viewport = MapViewport::default();
    viewport.set_from_coords(initial_coords);
    let c = initial_coords.normalized();
    viewport.fit_selection(960, 590);
    let req_key = (world_dir.to_path_buf(), dimension.to_string());
    let lock = MAP_WND_STATE.get_or_init(|| Mutex::new(None));
    let existing_hwnd = lock.lock().ok().and_then(|g| g.as_ref().map(|s| s.hwnd));
    if let Some(h) = existing_hwnd {
        if h != 0 && unsafe { IsWindow(h as HWND) } != 0 {
            let mut set_world_err: Option<String> = None;
            if let Ok(mut guard) = lock.lock() {
                if let Some(st) = guard.as_mut() {
                    if st.loaded_key.as_ref() != Some(&req_key) {
                        if let Err(e) = st.engine.set_world(world_dir, dimension) {
                            set_world_err = Some(e);
                        } else {
                            st.loaded_key = Some(req_key.clone());
                        }
                    }
                    if set_world_err.is_none() {
                        st.lang = lang;
                        st.scale = scale;
                        st.viewport = viewport;
                        st.on_apply = Some(Box::new(on_apply));
                    }
                }
            }
            if let Some(e) = set_world_err {
                return Err(e);
            }
            unsafe {
                sync_y_inputs(h as HWND, c.min_y, c.max_y);
                SendMessageW(GetDlgItem(h as HWND, MAP_ID_CHK_GRID), BM_SETCHECK_M, 0, 0);
                ShowWindow(h as HWND, SW_SHOWNORMAL);
                SetForegroundWindow(h as HWND);
                InvalidateRect(h as HWND, std::ptr::null(), 0);
            }
            return Ok(());
        }
    }

    let mut engine = WorldMapEngine::new(DEFAULT_MAX_CACHED_TILES);
    engine.set_world(world_dir, dimension)?;

    let (hinst, cls_name) = map_class();
    let title = to_wide(if lang == UiLang::Ru {
        "Карта мира"
    } else {
        "World map"
    });

    if let Ok(mut guard) = lock.lock() {
        *guard = Some(MapWindowState {
            hwnd: 0,
            lang,
            scale,
            engine,
            loaded_key: Some(req_key),
            viewport,
            picked_spawn_mc: None,
            drag_mode: DragMode::None,
            drag_start_px: (0, 0),
            drag_start_world: (0, 0),
            drag_orig_coords: initial_coords.normalized(),
            cursor_world: None,
            on_apply: Some(Box::new(on_apply)),
            gdi: MapGdiCache::default(),
        });
    }

    let (mx, my, mw, mh) = compute_child_window_placement(parent, 980, 720);
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            mx,
            my,
            mw,
            mh,
            parent,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        if let Ok(mut guard) = lock.lock() {
            *guard = None;
        }
        return Err("Failed creating interactive world map window".to_string());
    }
    if let Ok(mut guard) = lock.lock() {
        if let Some(st) = guard.as_mut() {
            st.hwnd = hwnd as isize;

        }
    }
    create_map_toolbar(hwnd, lang, c.min_y, c.max_y);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    Ok(())
}

unsafe fn dialog_font(hwnd: HWND) -> *mut std::ffi::c_void {
    let label = GetDlgItem(GetWindow(hwnd, GW_OWNER), crate::gui::ID_LBL_INSTANCE);
    let font = SendMessageW(label, WM_GETFONT, 0, 0);
    if font == 0 { GetStockObject(DEFAULT_GUI_FONT) } else { font as _ }
}

fn create_map_toolbar(hwnd: HWND, lang: UiLang, min_y: i32, max_y: i32) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let font = unsafe { dialog_font(hwnd) };
    let mk = |cls: &str, txt: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| unsafe {
        let wcls = to_wide(cls);
        let wtxt = to_wide(txt);
        let ex = if cls == "EDIT" { WS_EX_CLIENTEDGE } else { 0 };
        let clean_style = if cls == "EDIT" { style & !WS_BORDER } else { style };
        let c = CreateWindowExW(
            ex,
            wcls.as_ptr(),
            wtxt.as_ptr(),
            WS_CHILD | WS_VISIBLE | clean_style,
            x,
            y,
            w,
            h,
            hwnd,
            id as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(c, WM_SETFONT, font as WPARAM, 1);
        c
    };

    let ru = lang == UiLang::Ru;
    mk("BUTTON", if ru { "Игрок" } else { "Player" }, BS_PUSHBUTTON as u32, 8, 6, 68, 26, MAP_ID_CENTER_PLAYER);
    mk("BUTTON", if ru { "Спавн" } else { "Spawn" }, BS_PUSHBUTTON as u32, 80, 6, 68, 26, MAP_ID_CENTER_SPAWN);
    mk("BUTTON", "64x64", BS_PUSHBUTTON as u32, 156, 6, 56, 26, MAP_ID_SZ_64);
    mk("BUTTON", "128x128", BS_PUSHBUTTON as u32, 216, 6, 64, 26, MAP_ID_SZ_128);
    mk("BUTTON", "256x256", BS_PUSHBUTTON as u32, 284, 6, 64, 26, MAP_ID_SZ_256);
    mk("BUTTON", "512x512", BS_PUSHBUTTON as u32, 352, 6, 64, 26, MAP_ID_SZ_512);
    mk("STATIC", "Y:", 0, 426, 11, 18, 20, 0);
    mk("EDIT", &min_y.to_string(), WS_BORDER | ES_AUTOHSCROLL as u32, 446, 7, 46, 24, MAP_ID_EDIT_MINY);
    mk("STATIC", "..", 0, 495, 11, 14, 20, 0);
    mk("EDIT", &max_y.to_string(), WS_BORDER | ES_AUTOHSCROLL as u32, 511, 7, 46, 24, MAP_ID_EDIT_MAXY);
    mk("BUTTON", if ru { "Сетка" } else { "Grid" }, BS_AUTOCHECKBOX as u32, 568, 8, 66, 22, MAP_ID_CHK_GRID);
    mk("BUTTON", "−", BS_PUSHBUTTON as u32, 638, 6, 30, 26, MAP_MINUS);
    mk("BUTTON", "+", BS_PUSHBUTTON as u32, 670, 6, 30, 26, MAP_PLUS);
    mk("BUTTON", if ru { "Вписать" } else { "Fit area" }, BS_PUSHBUTTON as u32, 704, 6, 74, 26, MAP_FIT);
    mk("BUTTON", if ru { "Применить область" } else { "Apply selection" }, BS_DEFPUSHBUTTON as u32, 792, 6, 146, 26, MAP_ID_APPLY);
}

fn draw_map_canvas(hwnd: HWND, hdc: HDC) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);
    let (toolbar_h, status_h) = map_insets(hwnd);
    let view_h = (h - toolbar_h - status_h).max(1);

    let Some(lock) = map_state(hwnd).get() else { return };
    let Ok(mut guard) = lock.lock() else { return };
    let Some(st) = guard.as_mut() else { return };

    unsafe {
        // Double buffer for flicker-free map panning/zooming (reused across paints)
        let mem_dc = st.gdi.ensure_buffer(hdc, w, h);
        st.gdi.ensure_tools();
        let bg_bar = st.gdi.bg_bar as _;
        let bg_void = st.gdi.bg_void as _;

        // Background fills (toolbar, map void, status bar)
        let bar_rc = RECT { left: 0, top: 0, right: w, bottom: toolbar_h };
        let map_rc = RECT { left: 0, top: toolbar_h, right: w, bottom: toolbar_h + view_h };
        let st_rc = RECT { left: 0, top: toolbar_h + view_h, right: w, bottom: h };
        if toolbar_h > 0 {
            FillRect(mem_dc, &bar_rc, bg_bar);
        }
        FillRect(mem_dc, &map_rc, bg_void);
        if status_h > 0 {
            FillRect(mem_dc, &st_rc, bg_bar);
        }

        let clip = SaveDC(mem_dc);
        IntersectClipRect(mem_dc, 0, map_rc.top, w, map_rc.bottom);
        // Request visible regions asynchronously (never blocks UI thread)
        let (min_rx, min_rz, max_rx, max_rz) = st.viewport.visible_region_bounds(w, view_h);
        let notify_hwnd = st.hwnd;
        st.engine.request_visible_regions(
            min_rx,
            min_rz,
            max_rx,
            max_rz,
            Some(Arc::new(move || {
                if notify_hwnd != 0 {
                    PostMessageW(notify_hwnd as HWND, WM_APP_MAP_TILE_READY, 0, 0);
                }
            })),
        );

        SetStretchBltMode(mem_dc, STRETCH_DELETESCANS);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: REGION_BLOCKS,
            biHeight: -REGION_BLOCKS, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        for rz in min_rz..=max_rz {
            for rx in min_rx..=max_rx {
                let wx0 = (rx * REGION_BLOCKS) as f64;
                let wz0 = (rz * REGION_BLOCKS) as f64;
                let (sx0, sy0) = st.viewport.world_to_screen(wx0, wz0, w, view_h);
                let (sx1, sy1) = st.viewport.world_to_screen(
                    wx0 + REGION_BLOCKS as f64,
                    wz0 + REGION_BLOCKS as f64,
                    w,
                    view_h,
                );
                let dx = sx0.floor() as i32;
                let dy = toolbar_h + sy0.floor() as i32;
                let dw = (sx1.ceil() as i32 - sx0.floor() as i32).max(1);
                let dh = (sy1.ceil() as i32 - sy0.floor() as i32).max(1);

                if let Some(tile) = st.engine.get_cached_tile(rx, rz) {
                    StretchDIBits(
                        mem_dc,
                        dx,
                        dy,
                        dw,
                        dh,
                        0,
                        0,
                        REGION_BLOCKS,
                        REGION_BLOCKS,
                        tile.pixels_bgra.as_ptr() as *const _,
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                } else if st
                    .engine
                    .meta
                    .as_ref()
                    .is_some_and(|m| m.existing_regions.contains(&(rx, rz)))
                {
                    let r = RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh };
                    FrameRect(mem_dc, &r, bg_bar);
                }
            }
        }

        // Optional chunk & region grid lines
        if st.viewport.show_chunk_grid {
            if st.viewport.blocks_per_px <= 1.25 {
                let old_p = SelectObject(mem_dc, st.gdi.pen_chunk as _);
                let (w0x, w0z) = st.viewport.screen_to_world(0.0, 0.0, w, view_h);
                let (w1x, w1z) = st.viewport.screen_to_world(w as f64, view_h as f64, w, view_h);
                let cx0 = (w0x.floor() as i32).div_euclid(16) * 16;
                let cx1 = (w1x.ceil() as i32).div_euclid(16) * 16 + 16;
                let cz0 = (w0z.floor() as i32).div_euclid(16) * 16;
                let cz1 = (w1z.ceil() as i32).div_euclid(16) * 16 + 16;
                let mut x = cx0;
                while x <= cx1 {
                    let (sx, _) = st.viewport.world_to_screen(x as f64, 0.0, w, view_h);
                    let px = sx.round() as i32;
                    MoveToEx(mem_dc, px, toolbar_h, std::ptr::null_mut());
                    LineTo(mem_dc, px, toolbar_h + view_h);
                    x += 16;
                }
                let mut z = cz0;
                while z <= cz1 {
                    let (_, sy) = st.viewport.world_to_screen(0.0, z as f64, w, view_h);
                    let py = toolbar_h + sy.round() as i32;
                    MoveToEx(mem_dc, 0, py, std::ptr::null_mut());
                    LineTo(mem_dc, w, py);
                    z += 16;
                }
                SelectObject(mem_dc, old_p);
            }
            if st.viewport.show_region_grid {
                let old_p = SelectObject(mem_dc, st.gdi.pen_region as _);
                for rx in min_rx..=max_rx + 1 {
                    let (sx, _) = st.viewport.world_to_screen((rx * REGION_BLOCKS) as f64, 0.0, w, view_h);
                    let px = sx.round() as i32;
                    MoveToEx(mem_dc, px, toolbar_h, std::ptr::null_mut());
                    LineTo(mem_dc, px, toolbar_h + view_h);
                }
                for rz in min_rz..=max_rz + 1 {
                    let (_, sy) = st.viewport.world_to_screen(0.0, (rz * REGION_BLOCKS) as f64, w, view_h);
                    let py = toolbar_h + sy.round() as i32;
                    MoveToEx(mem_dc, 0, py, std::ptr::null_mut());
                    LineTo(mem_dc, w, py);
                }
                SelectObject(mem_dc, old_p);
            }
        }

        // Selection rectangle + corner resize handles
        let sel = st.viewport.to_coords();
        let (rx0, ry0) = st.viewport.world_to_screen(sel.min_x as f64, sel.min_z as f64, w, view_h);
        let (rx1, ry1) = st.viewport.world_to_screen(sel.max_x as f64 + 1.0, sel.max_z as f64 + 1.0, w, view_h);

        let x0 = rx0.round() as i32;
        let y0 = toolbar_h + ry0.round() as i32;
        let x1 = rx1.round() as i32;
        let y1 = toolbar_h + ry1.round() as i32;
        for sel_pen in [st.gdi.sel_pen_outer, st.gdi.sel_pen_inner] {
            let old_p = SelectObject(mem_dc, sel_pen as _);
            MoveToEx(mem_dc, x0, y0, std::ptr::null_mut());
            LineTo(mem_dc, x1, y0);
            LineTo(mem_dc, x1, y1);
            LineTo(mem_dc, x0, y1);
            LineTo(mem_dc, x0, y0);
            SelectObject(mem_dc, old_p);
        }
        let h_br = st.gdi.handle_br as _;
        for (hx, hy) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let hr = RECT { left: hx - 4, top: hy - 4, right: hx + 4, bottom: hy + 4 };
            FillRect(mem_dc, &hr, h_br);
        }

        // Player & World spawn & Picked Spawn markers
        let font = dialog_font(hwnd);
        let old_f = SelectObject(mem_dc, font);
        SetBkColor(mem_dc, rgb(21, 40, 60));

        if let Some(ref meta) = st.engine.meta {
            if let Some(sp) = meta.world_spawn {
                let (sx, sy) = st.viewport.world_to_screen(sp[0], sp[2], w, view_h);
                let px = sx.round() as i32;
                let py = toolbar_h + sy.round() as i32;
                let old_b = SelectObject(mem_dc, st.gdi.spawn_br as _);
                let pts = [
                    POINT { x: px, y: py - 7 },
                    POINT { x: px + 7, y: py },
                    POINT { x: px, y: py + 7 },
                    POINT { x: px - 7, y: py },
                ];
                Polygon(mem_dc, pts.as_ptr(), 4);
                SelectObject(mem_dc, old_b);
                SetTextColor(mem_dc, rgb(255, 230, 120));
                let lbl = to_wide(if st.lang == UiLang::Ru { "  Спавн  " } else { "  Spawn  " });
                TextOutW(mem_dc, px + 9, py - 7, lbl.as_ptr(), (lbl.len() - 1) as i32);
            }
            if let Some(pp) = meta.player_pos {
                let (sx, sy) = st.viewport.world_to_screen(pp[0], pp[2], w, view_h);
                let px = sx.round() as i32;
                let py = toolbar_h + sy.round() as i32;
                let old_b = SelectObject(mem_dc, st.gdi.player_br as _);
                Ellipse(mem_dc, px - 6, py - 6, px + 6, py + 6);
                SelectObject(mem_dc, old_b);
                SetTextColor(mem_dc, rgb(130, 255, 170));
                let lbl = to_wide(if st.lang == UiLang::Ru { "  Игрок  " } else { "  Player  " });
                TextOutW(mem_dc, px + 9, py - 7, lbl.as_ptr(), (lbl.len() - 1) as i32);
            }
        }
        if let Some(pk) = st.picked_spawn_mc {
            let (sx, sy) = st.viewport.world_to_screen(pk[0], pk[2], w, view_h);
            let px = sx.round() as i32;
            let py = toolbar_h + sy.round() as i32;
            let old_b = SelectObject(mem_dc, st.gdi.picked_br as _);
            Ellipse(mem_dc, px - 5, py - 5, px + 5, py + 5);
            SelectObject(mem_dc, old_b);
        }

        // Map scale bar & overlay notices
        let ru = st.lang == UiLang::Ru;
        let blocks = [16, 32, 64, 128, 256, 512, 1024].into_iter()
            .find(|&n| n as f64 / st.viewport.blocks_per_px >= 64.).unwrap_or(1024);
        let len = (blocks as f64 / st.viewport.blocks_per_px).round() as i32;
        let y = map_rc.bottom - 16;
        FillRect(mem_dc, &RECT { left: 10, top: y-23, right: 26+len, bottom: y+8 }, st.gdi.plate as _);
        FillRect(mem_dc, &RECT { left: 18, top: y, right: 18+len, bottom: y+2 }, bg_bar);
        SetTextColor(mem_dc, rgb(255,255,255));
        let scale = to_wide(&format!("{} {}",blocks, if ru { "бл." } else { "blocks" }));
        TextOutW(mem_dc,18,y-20,scale.as_ptr(),(scale.len()-1) as i32);
        if let Some(meta) = &st.engine.meta {
            let center = ((st.viewport.center_x.floor() as i32).div_euclid(REGION_BLOCKS),
                          (st.viewport.center_z.floor() as i32).div_euclid(REGION_BLOCKS));
            let message = if !meta.existing_regions.contains(&center) {
                Some(if ru { "В центре нет сохранённого региона" } else { "No saved region at the center" })
            } else if st.engine.get_cached_tile(center.0, center.1).is_none() {
                Some(if ru { "Загрузка…" } else { "Loading…" })
            } else { None };
            if let Some(msg) = message {
                let text = to_wide(msg);
                SetBkMode(mem_dc, windows_sys::Win32::Graphics::Gdi::OPAQUE as i32);
                TextOutW(mem_dc, 10, map_rc.top + 6, text.as_ptr(), (text.len()-1) as i32);
            }
        }
        if toolbar_h == 0 && st.engine.meta.is_none() {
            let text = to_wide(if ru { "Выберите доступный мир и измерение" } else { "Select an available world and dimension" });
            FillRect(mem_dc, &map_rc, bg_void);
            SetBkMode(mem_dc, TRANSPARENT as i32);
            TextOutW(mem_dc, 16, 16, text.as_ptr(), (text.len()-1) as i32);
        }
        SelectObject(mem_dc, old_f);
        RestoreDC(mem_dc, clip);
        if status_h > 0 {
            let est = crate::estimate_source_engine_limits(
                sel.size_x(),
                sel.size_y(),
                sel.size_z(),
                st.scale,
                32,
                0,
            );
            let cur_str = match st.cursor_world {
                Some((cx, cz)) => format!("X:{} Z:{}", cx, cz),
                None => "X: ?   Z: ?".to_string(),
            };
            let old_f = SelectObject(mem_dc, font);
            SetBkMode(mem_dc, TRANSPARENT as i32);
            let detail = if st.engine.cached_tile_count() == 0 {
                if ru { "Загрузка…".to_string() } else { "Loading…".to_string() }
            } else if st.viewport.show_chunk_grid {
                let dimension = st.engine.meta.as_ref().map(|m| m.dimension.as_str()).unwrap_or_default();
                format!("{}    •    {} {}", dimension, st.engine.cached_chunk_count(), if ru { "чанков" } else { "chunks" })
            } else { String::new() };
            let status = to_wide(&format!("{}   {} × {} × {}     |     X  {} … {}      Z  {} … {}     |     {}      {}",
                if ru { "Область" } else { "Selection" },sel.size_x(),sel.size_y(),sel.size_z(),sel.min_x,sel.max_x,sel.min_z,sel.max_z,cur_str,detail));
            SetTextColor(mem_dc, rgb(17,55,91));
            TextOutW(mem_dc,12,st_rc.top+5,status.as_ptr(),(status.len()-1) as i32);
            let hint = if ru { "Выделение (ЛКМ)      Перемещение (ПКМ)      Масштаб (колесо)      Точка появления (Shift + ЛКМ)" }
                else { "Left drag to select     •     Right drag to pan     •     Wheel to zoom     •     Shift + click to set spawn" };
            let help = to_wide(est.warnings.first().map(String::as_str).unwrap_or(hint));
            SetTextColor(mem_dc, if est.warnings.is_empty() {rgb(67,79,90)} else {rgb(159,64,10)});
            TextOutW(mem_dc,12,st_rc.top+27,help.as_ptr(),(help.len()-1) as i32);
            SelectObject(mem_dc, old_f);
        }

        BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    }
}

unsafe extern "system" fn map_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let (toolbar_h, status_h) = map_insets(hwnd);
    let get_xy = |lp: LPARAM| -> (i32, i32) {
        let x = (lp & 0xFFFF) as i16 as i32;
        let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    };
    let get_view_wh = || -> (i32, i32) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        ((rc.right - rc.left).max(1), (rc.bottom - rc.top - toolbar_h - status_h).max(1))
    };

    match msg {
        WM_GETMINMAXINFO => {
            (*(lparam as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 968, y: 380 };
            0
        }
        WM_ERASEBKGND => 1,
        WM_APP_MAP_TILE_READY => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            draw_map_canvas(hwnd, hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as f64 / 120.0;
            let (sx_scr, sy_scr) = get_xy(lparam);
            let mut pt = POINT { x: sx_scr, y: sy_scr };
            ScreenToClient(hwnd, &mut pt);
            let (vw, vh) = get_view_wh();
            if let Some(lock) = map_state(hwnd).get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(st) = g.as_mut() {
                        st.viewport.zoom_at(pt.x as f64, (pt.y - toolbar_h) as f64, delta, vw, vh);
                    }
                }
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (mx, my) = get_xy(lparam);
            if my >= toolbar_h {
                if let Some(lock) = map_state(hwnd).get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            st.drag_mode = DragMode::Pan;
                            st.drag_start_px = (mx, my);
                        }
                    }
                }
                SetCapture(hwnd);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let (mx, my) = get_xy(lparam);
            let (vw, vh) = get_view_wh();
            if my >= toolbar_h && my < toolbar_h + vh {
                let shift_down = (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0;
                if let Some(lock) = map_state(hwnd).get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            let (wx, wz) = st.viewport.screen_to_world(mx as f64, (my - toolbar_h) as f64, vw, vh);
                            let bx = wx.floor() as i32;
                            let bz = wz.floor() as i32;
                            if shift_down {
                                st.drag_mode = DragMode::PickSpawn;
                                SetCapture(hwnd);
                                st.picked_spawn_mc = Some([bx as f64 + 0.5, st.viewport.sel_max_y as f64, bz as f64 + 0.5]);
                            } else {
                                let handle = st.viewport.hit_test_handle(mx as f64, (my - toolbar_h) as f64, vw, vh);
                                st.drag_start_px = (mx, my);
                                st.drag_start_world = (bx, bz);
                                st.drag_orig_coords = st.viewport.to_coords();
                                st.drag_mode = match handle {
                                    SelectionHandle::None => {
                                        st.viewport.sel_min_x = bx;
                                        st.viewport.sel_max_x = bx;
                                        st.viewport.sel_min_z = bz;
                                        st.viewport.sel_max_z = bz;
                                        DragMode::NewSelection
                                    }
                                    SelectionHandle::Inside => DragMode::MoveSelection,
                                    other => DragMode::ResizeHandle(other),
                                };
                                SetCapture(hwnd);
                            }
                        }
                    }
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_MOUSEMOVE => {
            let (mx, my) = get_xy(lparam);
            let (vw, vh) = get_view_wh();
            let mut need_redraw = false;
            let mut status_only_redraw = false;
            if let Some(lock) = map_state(hwnd).get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(st) = g.as_mut() {
                        let (wx, wz) = st.viewport.screen_to_world(mx as f64, (my - toolbar_h) as f64, vw, vh);
                        let bx = wx.floor() as i32;
                        let bz = wz.floor() as i32;
                        let prev_cursor = st.cursor_world;
                        st.cursor_world = Some((bx, bz));
                        let cursor_changed = st.cursor_world != prev_cursor;
                        match st.drag_mode {
                            DragMode::Pan => {
                                let dx = (mx - st.drag_start_px.0) as f64;
                                let dy = (my - st.drag_start_px.1) as f64;
                                if dx != 0.0 || dy != 0.0 {
                                    st.viewport.pan_by_pixels(dx, dy);
                                    st.drag_start_px = (mx, my);
                                    need_redraw = true;
                                } else if status_h > 0 && cursor_changed {
                                    status_only_redraw = true;
                                }
                            }
                            DragMode::NewSelection => {
                                let prev_sel = st.viewport.to_coords();
                                st.viewport.sel_min_x = st.drag_start_world.0.min(bx);
                                st.viewport.sel_max_x = st.drag_start_world.0.max(bx);
                                st.viewport.sel_min_z = st.drag_start_world.1.min(bz);
                                st.viewport.sel_max_z = st.drag_start_world.1.max(bz);
                                if st.viewport.to_coords() != prev_sel {
                                    need_redraw = true;
                                } else if status_h > 0 && cursor_changed {
                                    status_only_redraw = true;
                                }
                            }
                            DragMode::MoveSelection => {
                                let prev_sel = st.viewport.to_coords();
                                let dx = bx - st.drag_start_world.0;
                                let dz = bz - st.drag_start_world.1;
                                st.viewport.sel_min_x = st.drag_orig_coords.min_x + dx;
                                st.viewport.sel_max_x = st.drag_orig_coords.max_x + dx;
                                st.viewport.sel_min_z = st.drag_orig_coords.min_z + dz;
                                st.viewport.sel_max_z = st.drag_orig_coords.max_z + dz;
                                if st.viewport.to_coords() != prev_sel {
                                    need_redraw = true;
                                } else if status_h > 0 && cursor_changed {
                                    status_only_redraw = true;
                                }
                            }
                            DragMode::ResizeHandle(h) => {
                                let prev_sel = st.viewport.to_coords();
                                let o = st.drag_orig_coords;
                                match h {
                                    SelectionHandle::Left => st.viewport.sel_min_x = bx.min(o.max_x),
                                    SelectionHandle::Right => st.viewport.sel_max_x = bx.max(o.min_x),
                                    SelectionHandle::Top => st.viewport.sel_min_z = bz.min(o.max_z),
                                    SelectionHandle::Bottom => st.viewport.sel_max_z = bz.max(o.min_z),
                                    SelectionHandle::TopLeft => {
                                        st.viewport.sel_min_x = bx.min(o.max_x);
                                        st.viewport.sel_min_z = bz.min(o.max_z);
                                    }
                                    SelectionHandle::TopRight => {
                                        st.viewport.sel_max_x = bx.max(o.min_x);
                                        st.viewport.sel_min_z = bz.min(o.max_z);
                                    }
                                    SelectionHandle::BottomLeft => {
                                        st.viewport.sel_min_x = bx.min(o.max_x);
                                        st.viewport.sel_max_z = bz.max(o.min_z);
                                    }
                                    SelectionHandle::BottomRight => {
                                        st.viewport.sel_max_x = bx.max(o.min_x);
                                        st.viewport.sel_max_z = bz.max(o.min_z);
                                    }
                                    _ => {}
                                }
                                if st.viewport.to_coords() != prev_sel {
                                    need_redraw = true;
                                } else if status_h > 0 && cursor_changed {
                                    status_only_redraw = true;
                                }
                            }
                            DragMode::None | DragMode::PickSpawn => {
                                if status_h > 0 && cursor_changed {
                                    status_only_redraw = true;
                                }
                            }
                        }
                    }
                }
            }
            if need_redraw {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            } else if status_only_redraw {
                let st_rc = RECT {
                    left: 0,
                    top: toolbar_h + vh,
                    right: vw,
                    bottom: toolbar_h + vh + status_h,
                };
                InvalidateRect(hwnd, &st_rc, 0);
            }
            0
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let payload = map_state(hwnd).get().and_then(|l| l.lock().ok()).and_then(|mut g| {
                let st = g.as_mut()?;
                let drag = std::mem::replace(&mut st.drag_mode, DragMode::None);
                if toolbar_h != 0 || msg != WM_LBUTTONUP || matches!(drag, DragMode::None | DragMode::Pan) {
                    return None;
                }
                let spawn = if matches!(drag, DragMode::PickSpawn) { st.picked_spawn_mc } else { None };
                Some((st.viewport.to_coords(), spawn))
            });
            ReleaseCapture();
            if let Some((coords, spawn)) = payload {
                crate::gui::apply_map_pick(coords, spawn);
            }
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = wparam as HDC;
            SetBkMode(hdc, TRANSPARENT as i32);
            GetStockObject(WHITE_BRUSH) as LRESULT
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as i32;
            if matches!(id, MAP_ID_EDIT_MINY | MAP_ID_EDIT_MAXY) {
                if (wparam >> 16) == EN_CHANGE as usize {
                    if let Ok(value) = read_ctrl_text(hwnd, id).trim().parse::<i32>() {
                        if let Some(mut guard) = map_state(hwnd).get().and_then(|l| l.lock().ok()) {
                            if let Some(st) = guard.as_mut() {
                                if id == MAP_ID_EDIT_MINY {
                                    st.viewport.sel_min_y = value;
                                } else {
                                    st.viewport.sel_max_y = value;
                                }
                            }
                        }
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
                return 0;
            }
            let mut apply_payload: Option<(WorldCoords, Option<[f64; 3]>)> = None;
            if let Some(lock) = map_state(hwnd).get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(st) = g.as_mut() {
                        match id {
                            MAP_FIT | MAP_PLUS | MAP_MINUS => {
                                let (w,h) = get_view_wh();
                                if id == MAP_FIT {
                                    st.viewport.fit_selection(w,h);
                                } else {
                                    st.viewport.zoom_at(w as f64 / 2., h as f64 / 2., if id == MAP_PLUS { 1. } else { -1. }, w,h);
                                }
                            }
                            MAP_ID_CENTER_PLAYER => {
                                if let Some(p) = st.engine.meta.as_ref().and_then(|m| m.player_pos) {
                                    st.viewport.center_x = p[0];
                                    st.viewport.center_z = p[2];
                                }
                            }
                            MAP_ID_CENTER_SPAWN => {
                                if let Some(p) = st.engine.meta.as_ref().and_then(|m| m.world_spawn) {
                                    st.viewport.center_x = p[0];
                                    st.viewport.center_z = p[2];
                                }
                            }
                            MAP_ID_SZ_64 | MAP_ID_SZ_128 | MAP_ID_SZ_256 | MAP_ID_SZ_512 => {
                                let sz = match id {
                                    MAP_ID_SZ_64 => 64,
                                    MAP_ID_SZ_128 => 128,
                                    MAP_ID_SZ_256 => 256,
                                    _ => 512,
                                };
                                let cx = st.viewport.center_x.round() as i32;
                                let cz = st.viewport.center_z.round() as i32;
                                st.viewport.apply_quick_square(cx, cz, sz);
                                let (w,h) = get_view_wh();
                                st.viewport.fit_selection(w,h);
                            }
                            MAP_ID_CHK_GRID => {
                                let chk = SendMessageW(GetDlgItem(hwnd, MAP_ID_CHK_GRID), BM_GETCHECK_M, 0, 0) != 0;
                                st.viewport.show_chunk_grid = chk;
                                st.viewport.show_region_grid = chk;
                            }
                            MAP_ID_APPLY => {
                                if let Ok(v) = read_ctrl_text(hwnd, MAP_ID_EDIT_MINY).trim().parse::<i32>() {
                                    st.viewport.sel_min_y = v;
                                }
                                if let Ok(v) = read_ctrl_text(hwnd, MAP_ID_EDIT_MAXY).trim().parse::<i32>() {
                                    st.viewport.sel_max_y = v;
                                }
                                apply_payload = Some((st.viewport.to_coords(), st.picked_spawn_mc));
                            }
                            _ => {}
                        }
                    }
                }
            }
            if let Some((coords, picked)) = apply_payload {
                if let Some(lock) = map_state(hwnd).get() {
                    if let Ok(g) = lock.lock() {
                        if let Some(ref st) = *g {
                            if let Some(ref cb) = st.on_apply {
                                cb(coords, picked);
                            }
                        }
                    }
                }
                DestroyWindow(hwnd);
                return 0;
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            if let Some(lock) = map_state(hwnd).get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(st) = g.as_mut() {
                        st.gdi.destroy();
                        st.hwnd = 0;
                    }
                    *g = None;
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ============================================================================
// Map Settings Window (Clouds, Lighting, Spawn, Filters Summary, Optimization)
// ============================================================================

type StudioApplyCallback = Box<dyn Fn(V27ExtraSettings) + Send + Sync>;

struct StudioState {
    pages: Vec<(usize, isize)>,
    hwnd: isize,
    lang: UiLang,
    world_dir: Option<PathBuf>,
    settings: V27ExtraSettings,
    on_apply: Option<StudioApplyCallback>,
}

static STUDIO_STATE: OnceLock<Mutex<Option<StudioState>>> = OnceLock::new();
static STUDIO_CLASS_REG: OnceLock<()> = OnceLock::new();

pub fn open_v27_studio_window(
    parent: HWND,
    initial: V27ExtraSettings,
    world_dir: Option<PathBuf>,
    lang: UiLang,
    on_apply: impl Fn(V27ExtraSettings) + Send + Sync + 'static,
) {
    let lock = STUDIO_STATE.get_or_init(|| Mutex::new(None));
    let dpi = unsafe {
        let hdc = windows_sys::Win32::Graphics::Gdi::GetDC(parent);
        let d = if !hdc.is_null() {
            let px = windows_sys::Win32::Graphics::Gdi::GetDeviceCaps(
                hdc,
                windows_sys::Win32::Graphics::Gdi::LOGPIXELSX as i32,
            );
            windows_sys::Win32::Graphics::Gdi::ReleaseDC(parent, hdc);
            px
        } else {
            96
        };
        d.max(96)
    };
    let sc = |v: i32| (v * dpi + 48) / 96;
    let existing = lock.lock().ok().and_then(|g| g.as_ref().map(|s| s.hwnd));
    if let Some(h) = existing {
        if h != 0 && unsafe { IsWindow(h as HWND) } != 0 {
            let (wx, wy, ww, wh) = compute_child_window_placement(parent, sc(660), sc(406));
            unsafe {
                SetWindowPos(
                    h as HWND,
                    std::ptr::null_mut(),
                    wx,
                    wy,
                    ww,
                    wh,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                ShowWindow(h as HWND, SW_SHOWNORMAL);
                SetForegroundWindow(h as HWND);
            }
            return;
        }
    }

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let cls = to_wide("McgmV27StudioClass");
    STUDIO_CLASS_REG.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(studio_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: GetStockObject(WHITE_BRUSH),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
        };
        RegisterClassW(&wc);
    });

    if let Ok(mut g) = lock.lock() {
        *g = Some(StudioState {
            pages: Vec::new(),
            hwnd: 0,
            lang,
            world_dir,
            settings: initial.clone(),
            on_apply: Some(Box::new(on_apply)),
        });
    }

    let title = to_wide(if lang == UiLang::Ru {
        "Параметры карты"
    } else {
        "Map settings"
    });
    let (wx, wy, ww, wh) = compute_child_window_placement(parent, sc(660), sc(406));
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            wx,
            wy,
            ww,
            wh,
            parent,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    if let Ok(mut g) = lock.lock() {
        if let Some(st) = g.as_mut() {
            st.hwnd = hwnd as isize;
        }
    }
    populate_studio_controls(hwnd, &initial, lang, dpi);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
    }
}

fn populate_studio_controls(hwnd: HWND, s: &V27ExtraSettings, lang: UiLang, dpi: i32) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let font = unsafe { dialog_font(hwnd) };
    let ru = lang == UiLang::Ru;
    let sc = |v: i32| (v * dpi + 48) / 96;
    let mut pages = Vec::new();
    let page = std::cell::Cell::new(None::<usize>);
    let mut mk = |cls: &str, txt: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| unsafe {
        let wcls = to_wide(cls);
        let wtxt = to_wide(txt);
        let ex = if cls == "EDIT" { WS_EX_CLIENTEDGE } else { 0 };
        let clean_style = if cls == "EDIT" { style & !WS_BORDER } else { style };
        let c = CreateWindowExW(
            ex,
            wcls.as_ptr(),
            wtxt.as_ptr(),
            WS_CHILD | WS_VISIBLE | clean_style,
            sc(x),
            sc(y),
            sc(w),
            sc(h),
            hwnd,
            id as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(c, WM_SETFONT, font as WPARAM, 1);
        if let Some(index) = page.get() {
            pages.push((index, c as isize));
            if index != 0 { ShowWindow(c, SW_HIDE); }
        }
        c
    };

    let tabs = mk("SysTabControl32", "", WS_TABSTOP | WS_CLIPSIBLINGS, 8, 8, 628, 24, ST_TABS);
    let labels = if ru { ["Графика", "Появление", "Блоки", "Оптимизация"] }
        else { ["Graphics", "Spawn", "Blocks", "Performance"] };
    for (i, label) in labels.iter().enumerate() {
        let mut text = to_wide(label);
        unsafe {
            let mut item: TCITEMW = std::mem::zeroed();
            item.mask = TCIF_TEXT;
            item.pszText = text.as_mut_ptr();
            SendMessageW(tabs, TCM_INSERTITEMW, i, &item as *const _ as LPARAM);
        }
    }

    // 1. Graphics (Fog, View Distance, Clouds, Shading/Color)
    page.set(Some(0));
    mk("BUTTON", if ru { "Атмосферный туман и облака" } else { "Atmospheric fog and clouds" }, BS_GROUPBOX as u32, 12, 40, 620, 96, 0);
    mk("STATIC", if ru { "Туман:" } else { "Fog:" }, 0, 24, 66, 60, 20, 0);
    let cb_fog = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 86, 62, 134, 160, ST_COMBO_FOG);
    for item in if ru { ["Автоматически", "Выключен", "Слабый", "Стандартный", "Плотный"] } else { ["Auto", "Off", "Light", "Standard", "Dense"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_fog, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let fog_idx = match s.fog_mode.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => 1,
        "light" => 2,
        "standard" => 3,
        "dense" => 4,
        _ => 0,
    };
    unsafe { SendMessageW(cb_fog, CB_SETCURSEL, fog_idx, 0) };

    mk("STATIC", if ru { "Дальность:" } else { "View dist:" }, 0, 232, 66, 76, 20, 0);
    let cb_view = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 310, 62, 126, 180, ST_COMBO_VIEW_DIST);
    for item in if ru { ["Автоматически", "64 блока", "128 блоков", "192 блока", "256 блоков", "320 блоков"] } else { ["Auto", "64 blocks", "128 blocks", "192 blocks", "256 blocks", "320 blocks"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_view, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let view_idx = match s.view_distance_blocks {
        64 => 1,
        128 => 2,
        192 => 3,
        256 => 4,
        320 => 5,
        _ => 0,
    };
    unsafe { SendMessageW(cb_view, CB_SETCURSEL, view_idx, 0) };

    mk("STATIC", if ru { "Облака:" } else { "Clouds:" }, 0, 446, 66, 56, 20, 0);
    let cb_clouds = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 504, 62, 116, 120, ST_COMBO_CLOUDS);
    for item in if ru { ["Анимированные", "Неподвижные", "Выключены"] } else { ["Animated", "Static", "Off"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_clouds, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let cloud_idx = match s.cloud_mode.as_str() {
        "static" => 1,
        "off" => 2,
        _ => 0,
    };
    unsafe { SendMessageW(cb_clouds, CB_SETCURSEL, cloud_idx, 0) };

    let chk_cf = mk("BUTTON", if ru { "Плавное исчезновение облаков" } else { "Smooth cloud fade" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 24, 98, 280, 22, ST_CHK_CLOUD_FADE);
    unsafe { SendMessageW(chk_cf, BM_SETCHECK_M, usize::from(s.cloud_smooth_fade), 0) };

    mk("BUTTON", if ru { "Освещение и цветокоррекция" } else { "Lighting and color grading" }, BS_GROUPBOX as u32, 12, 144, 620, 76, 0);
    mk("STATIC", if ru { "Тени:" } else { "Shading:" }, 0, 24, 172, 56, 20, 0);
    mk("EDIT", &format!("{:.2}", s.ao_strength), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 82, 169, 52, 22, ST_EDIT_AO);
    mk("STATIC", if ru { "Яркость:" } else { "Brightness:" }, 0, 154, 172, 68, 20, 0);
    mk("EDIT", &format!("{:.2}", s.brightness), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 224, 169, 52, 22, ST_EDIT_BRIGHT);
    mk("STATIC", if ru { "Насыщенность:" } else { "Saturation:" }, 0, 296, 172, 100, 20, 0);
    mk("EDIT", &format!("{:.2}", s.saturation), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 398, 169, 52, 22, ST_EDIT_SAT);
    mk("STATIC", if ru { "Тени и насыщенность: 0..2, яркость: 0.4..2 (по умолчанию 1.00)." } else { "Shading and saturation: 0..2, brightness: 0.4..2 (default 1.00)." }, 0, 24, 196, 588, 18, 0);

    // 2. Spawn
    page.set(Some(1));
    mk("BUTTON", if ru { "Точка появления и направление взгляда" } else { "Spawn point and view direction" }, BS_GROUPBOX as u32, 12, 40, 620, 76, 0);
    mk("STATIC", if ru { "Режим:" } else { "Mode:" }, 0, 24, 68, 52, 20, 0);
    let cb_sp = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 78, 64, 148, 160, ST_COMBO_SPAWN);
    let sp_labels: &[&str] = if ru {
        &["Позиция игрока", "Спавн мира", "Центр региона", "Безопасное место", "Свои координаты", "Выбор на карте"]
    } else {
        &["Player position", "World spawn", "Region center", "Safe location", "Coordinates", "Select on map"]
    };
    for lbl in sp_labels {
        let w = to_wide(lbl);
        unsafe { SendMessageW(cb_sp, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let sp_idx = match s.spawn.mode {
        SpawnMode::PlayerLast => 0,
        SpawnMode::WorldSpawn => 1,
        SpawnMode::RegionCenter => 2,
        SpawnMode::AutoSafe => 3,
        SpawnMode::Custom => 4,
        SpawnMode::MapPick => 5,
    };
    unsafe { SendMessageW(cb_sp, CB_SETCURSEL, sp_idx, 0) };
    let spc = s.spawn.custom_mc.unwrap_or([0.0, 64.0, 0.0]);
    mk("STATIC", "X:", 0, 236, 68, 16, 20, 0);
    mk("EDIT", &format!("{:.1}", spc[0]), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 254, 65, 56, 22, ST_EDIT_SP_X);
    mk("STATIC", "Y:", 0, 316, 68, 16, 20, 0);
    mk("EDIT", &format!("{:.1}", spc[1]), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 334, 65, 56, 22, ST_EDIT_SP_Y);
    mk("STATIC", "Z:", 0, 396, 68, 16, 20, 0);
    mk("EDIT", &format!("{:.1}", spc[2]), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 414, 65, 56, 22, ST_EDIT_SP_Z);
    mk("STATIC", if ru { "Угол:" } else { "Yaw:" }, 0, 478, 68, 36, 20, 0);
    mk("EDIT", &format!("{:.0}", s.spawn.yaw), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 518, 65, 56, 22, ST_EDIT_SP_YAW);
    mk("STATIC", if ru { "Чтобы задать точку на карте, удерживайте Shift и щёлкните по местности." } else { "Hold Shift and click on the map to set the spawn point." }, 0, 24, 92, 588, 18, 0);

    // 3. Block Filters & Replacements (compact summary + dedicated visual editor button)
    page.set(Some(2));
    mk("BUTTON", if ru { "Фильтры и замены блоков" } else { "Block filters and replacements" }, BS_GROUPBOX as u32, 12, 40, 620, 68, 0);
    let summary = format_filter_summary(&s.block_filter, lang);
    mk("STATIC", &summary, 0, 24, 68, 334, 24, ST_LBL_FLT_SUMMARY);
    mk("BUTTON", if ru { "Фильтры и замены…" } else { "Filters and replacements…" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 364, 64, 166, 26, ST_BTN_FLT_OPEN);
    mk("BUTTON", if ru { "Сбросить" } else { "Reset" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 536, 64, 80, 26, ST_BTN_FLT_RESET);

    // 4. Optimization & Memory
    page.set(Some(3));
    mk("BUTTON", if ru { "Профиль и стратегия экспорта" } else { "Optimization profile & strategy" }, BS_GROUPBOX as u32, 12, 40, 620, 90, 0);
    mk("STATIC", if ru { "Профиль:" } else { "Profile:" }, 0, 24, 65, 68, 20, 0);
    let cb_prof = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 94, 61, 134, 160, ST_COMBO_PROFILE);
    for item in if ru { ["Авто (рекомендуется)", "Качество", "Баланс", "Большой мир", "Расширенный"] } else { ["Automatic", "Quality", "Balanced", "Large World", "Advanced"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_prof, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let prof_idx = match s.optimization_profile.as_str() {
        "quality" => 1,
        "balanced" => 2,
        "large-world" => 3,
        "advanced" => 4,
        _ => 0,
    };
    unsafe { SendMessageW(cb_prof, CB_SETCURSEL, prof_idx, 0) };

    mk("STATIC", if ru { "Вода:" } else { "Water:" }, 0, 240, 65, 48, 20, 0);
    let cb_wat = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 290, 61, 134, 140, ST_COMBO_WATER_MODE);
    for item in if ru { ["Авто", "Гибридная", "Runtime Lua", "Нативная BSP"] } else { ["Auto", "Hybrid", "Runtime Lua", "Native BSP"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_wat, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let wat_idx = match s.water_mode.as_str() {
        "hybrid" => 1,
        "runtime" => 2,
        "native" => 3,
        _ => 0,
    };
    unsafe { SendMessageW(cb_wat, CB_SETCURSEL, wat_idx, 0) };

    mk("STATIC", if ru { "Листва:" } else { "Leaves:" }, 0, 436, 65, 52, 20, 0);
    let cb_fq = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 490, 61, 128, 120, ST_COMBO_FOLIAGE_QUAL);
    for item in if ru { ["Fancy (mip+alpha)", "Fast (без дыр)"] } else { ["Fancy (mip+alpha)", "Fast (opaque)"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_fq, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let fq_idx = if s.foliage_quality.eq_ignore_ascii_case("fast") { 1 } else { 0 };
    unsafe { SendMessageW(cb_fq, CB_SETCURSEL, fq_idx, 0) };

    let chk_fh = mk("BUTTON", if ru { "Полная высота (-64..319)" } else { "Full height (-64..319)" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 24, 96, 185, 22, ST_CHK_FULL_HEIGHT);
    let chk_seal = mk("BUTTON", if ru { "Закрыть срез дна" } else { "Seal cut boundaries" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 218, 96, 170, 22, ST_CHK_SEAL_CUT);
    let chk_mm = mk("BUTTON", if ru { "Разбить на карты" } else { "Multi-map split" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 396, 96, 180, 22, ST_CHK_MULTI_MAP);
    unsafe {
        SendMessageW(chk_fh, BM_SETCHECK_M, usize::from(s.full_height), 0);
        SendMessageW(chk_seal, BM_SETCHECK_M, usize::from(s.seal_cut_boundaries), 0);
        SendMessageW(chk_mm, BM_SETCHECK_M, usize::from(s.multi_map), 0);
    }

    mk("BUTTON", if ru { "Оптимизация геометрии" } else { "Geometry optimization" }, BS_GROUPBOX as u32, 12, 136, 620, 96, 0);
    let chk_cull = mk("BUTTON", if ru { "Отсечение скрытых граней" } else { "Cull hidden faces" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 24, 158, 260, 22, ST_CHK_CULL_HIDDEN);
    let chk_grass = mk("BUTTON", if ru { "Оптимизация травы и снега" } else { "Optimize grass and snow" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 24, 182, 260, 22, ST_CHK_OPT_GRASS_SNOW);
    let chk_fol = mk("BUTTON", if ru { "Оптимизация дальней растительности" } else { "Optimize distant vegetation" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 300, 158, 310, 22, ST_CHK_OPT_FOLIAGE);
    let chk_cav = mk("BUTTON", if ru { "Агрессивное удаление закрытых полостей" } else { "Aggressive sealed cavity removal" }, BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 24, 206, 310, 22, ST_CHK_SEALED_CAVITIES);
    unsafe {
        SendMessageW(chk_cull, BM_SETCHECK_M, usize::from(s.cull_hidden_faces), 0);
        SendMessageW(chk_grass, BM_SETCHECK_M, usize::from(s.optimize_grass_snow), 0);
        SendMessageW(chk_fol, BM_SETCHECK_M, usize::from(s.optimize_distant_foliage), 0);
        SendMessageW(chk_cav, BM_SETCHECK_M, usize::from(s.remove_sealed_cavities), 0);
    }
    mk("STATIC", if ru { "Дальность растительности:" } else { "Vegetation dist:" }, 0, 300, 186, 174, 20, 0);
    let cb_fol = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 478, 182, 134, 160, ST_COMBO_FOLIAGE_DIST);
    for item in if ru { ["Автоматически", "64 блока", "96 блоков", "128 блоков", "160 блоков", "192 блока"] } else { ["Auto", "64 blocks", "96 blocks", "128 blocks", "160 blocks", "192 blocks"] } {
        let w = to_wide(item);
        unsafe { SendMessageW(cb_fol, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    let fol_idx = match s.foliage_distance_blocks {
        64 => 1,
        96 => 2,
        128 => 3,
        160 => 4,
        192 => 5,
        _ => 0,
    };
    unsafe {
        SendMessageW(cb_fol, CB_SETCURSEL, fol_idx, 0);
        EnableWindow(cb_fol, i32::from(s.optimize_distant_foliage));
    }

    mk("STATIC", if ru { "Экспорт &рельефа:" } else { "&Terrain export:" }, 0, 346, 210, 128, 20, 0);
    let cb_terrain = mk("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 478, 206, 134, 120, ST_COMBO_TERRAIN_MODE);
    for (index, (mode, russian, english)) in TERRAIN_MODES.into_iter().enumerate() {
        let label = to_wide(if ru { russian } else { english });
        unsafe {
            SendMessageW(cb_terrain, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
            if mode == s.terrain_mode {
                SendMessageW(cb_terrain, CB_SETCURSEL, index, 0);
            }
        }
    }

    let (cur_ram, peak_ram) = crate::query_process_memory_mb();
    let opt_hdr = if ru {
        format!("Сборка и память (RAM: {:.0} MiB, пик {:.0} MiB)", cur_ram, peak_ram)
    } else {
        format!("Build and memory (RAM: {:.0} MiB, peak {:.0} MiB)", cur_ram, peak_ram)
    };
    mk("BUTTON", &opt_hdr, BS_GROUPBOX as u32, 12, 238, 620, 74, 0);
    mk("STATIC", if ru { "Чанк:" } else { "Chunk:" }, 0, 24, 264, 54, 20, 0);
    mk("EDIT", &s.chunk_size_override.to_string(), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 80, 261, 46, 22, ST_EDIT_CHUNK_SZ);
    mk("STATIC", if ru { "Верт. срез:" } else { "Vert. chunk:" }, 0, 138, 264, 78, 20, 0);
    mk("EDIT", &s.vertical_chunk_size.to_string(), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 220, 261, 46, 22, ST_EDIT_VERT_CHUNK);
    mk("STATIC", if ru { "Потоки:" } else { "Workers:" }, 0, 280, 264, 62, 20, 0);
    mk("EDIT", &s.max_workers_override.to_string(), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 346, 261, 46, 22, ST_EDIT_WORKERS);
    mk("STATIC", if ru { "Коллизия:" } else { "Collision:" }, 0, 406, 264, 72, 20, 0);
    mk("EDIT", &s.max_convex_override.to_string(), WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP, 482, 261, 58, 22, ST_EDIT_MAX_CONVEX);
    mk("STATIC", if ru { "Оставьте 0 для автоматического выбора." } else { "Leave 0 to choose automatically." }, 0, 24, 288, 588, 18, 0);

    unsafe { update_spawn_fields(hwnd) };
    // Bottom buttons
    page.set(None);
    mk("BUTTON", if ru { "Применить" } else { "Apply" }, BS_DEFPUSHBUTTON as u32 | WS_TABSTOP, 424, 322, 100, 28, ST_BTN_APPLY);
    mk("BUTTON", if ru { "Отмена" } else { "Cancel" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 532, 322, 100, 28, ST_BTN_CLOSE);
    if let Some(mut g) = STUDIO_STATE.get().and_then(|l| l.lock().ok()) {
        if let Some(st) = g.as_mut() { st.pages = pages; }
    }
}

fn update_studio_filter_summary(hwnd: HWND) {
    if let Some(lock) = STUDIO_STATE.get() {
        if let Ok(g) = lock.lock() {
            if let Some(ref st) = *g {
                let txt = format_filter_summary(&st.settings.block_filter, st.lang);
                set_ctrl_text(hwnd, ST_LBL_FLT_SUMMARY, &txt);
            }
        }
    }
}

unsafe fn update_spawn_fields(hwnd: HWND) {
    let mode = SendMessageW(GetDlgItem(hwnd, ST_COMBO_SPAWN), CB_GETCURSEL, 0, 0);
    for id in [ST_EDIT_SP_X, ST_EDIT_SP_Y, ST_EDIT_SP_Z] {
        EnableWindow(GetDlgItem(hwnd, id), i32::from(matches!(mode, 4 | 5)));
    }
}

unsafe extern "system" fn studio_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NOTIFY if lparam != 0 => {
            let hdr = &*(lparam as *const NMHDR);
            if hdr.idFrom == ST_TABS as usize && hdr.code == TCN_SELCHANGE {
                let selected = SendMessageW(hdr.hwndFrom, TCM_GETCURSEL, 0, 0) as usize;
                let pages = STUDIO_STATE.get().and_then(|l| l.lock().ok())
                    .and_then(|g| g.as_ref().map(|st| st.pages.clone())).unwrap_or_default();
                // Clear the old page before transparent labels cover the same area.
                for &(_, control) in &pages {
                    ShowWindow(control as HWND, SW_HIDE);
                }
                RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(),
                    RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW);
                for (index, control) in pages {
                    if index == selected { ShowWindow(control as HWND, SW_SHOW); }
                }
            }
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = wparam as HDC;
            SetBkMode(hdc, TRANSPARENT as i32);
            GetStockObject(WHITE_BRUSH) as LRESULT
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as i32;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == ST_COMBO_SPAWN && code == CBN_SELCHANGE {
                update_spawn_fields(hwnd);
            }
            if id == ST_CHK_OPT_FOLIAGE && code == BN_CLICKED {
                let fol_on = SendMessageW(GetDlgItem(hwnd, ST_CHK_OPT_FOLIAGE), BM_GETCHECK_M, 0, 0) != 0;
                EnableWindow(GetDlgItem(hwnd, ST_COMBO_FOLIAGE_DIST), i32::from(fol_on));
            }
            if id == ST_BTN_FLT_OPEN && code == BN_CLICKED {
                let (cfg, wd, lang) = match STUDIO_STATE.get().and_then(|l| l.lock().ok()) {
                    Some(g) => match g.as_ref() {
                        Some(st) => (st.settings.block_filter.clone(), st.world_dir.clone(), st.lang),
                        None => return 0,
                    },
                    None => return 0,
                };
                let parent_isize = hwnd as isize;
                crate::gui_filters::open_block_filters_window(hwnd, cfg, wd, lang, move |new_cfg| {
                    if let Some(lock) = STUDIO_STATE.get() {
                        if let Ok(mut g) = lock.lock() {
                            if let Some(st) = g.as_mut() {
                                st.settings.block_filter = new_cfg;
                            }
                        }
                    }
                    update_studio_filter_summary(parent_isize as HWND);
                });
                return 0;
            }
            if id == ST_BTN_FLT_RESET && code == BN_CLICKED {
                if let Some(lock) = STUDIO_STATE.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            st.settings.block_filter = BlockFilterConfig::default();
                        }
                    }
                }
                update_studio_filter_summary(hwnd);
                return 0;
            }
            if id == ST_BTN_CLOSE || (id == IDCANCEL && code == 0) {
                DestroyWindow(hwnd);
                return 0;
            }
            if id == ST_BTN_APPLY {
                let mut updated: Option<V27ExtraSettings> = None;
                if let Some(lock) = STUDIO_STATE.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            let mut s = st.settings.clone();
                            let fog_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_FOG), CB_GETCURSEL, 0, 0);
                            s.fog_mode = match fog_sel {
                                1 => "off".to_string(),
                                2 => "light".to_string(),
                                3 => "standard".to_string(),
                                4 => "dense".to_string(),
                                _ => "auto".to_string(),
                            };
                            let view_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_VIEW_DIST), CB_GETCURSEL, 0, 0);
                            s.view_distance_blocks = match view_sel {
                                1 => 64,
                                2 => 128,
                                3 => 192,
                                4 => 256,
                                5 => 320,
                                _ => 0,
                            };
                            let cloud_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_CLOUDS), CB_GETCURSEL, 0, 0);
                            s.cloud_mode = match cloud_sel {
                                1 => "static".to_string(),
                                2 => "off".to_string(),
                                _ => "animated".to_string(),
                            };
                            s.cloud_smooth_fade = SendMessageW(GetDlgItem(hwnd, ST_CHK_CLOUD_FADE), BM_GETCHECK_M, 0, 0) != 0;
                            s.cull_hidden_faces = SendMessageW(GetDlgItem(hwnd, ST_CHK_CULL_HIDDEN), BM_GETCHECK_M, 0, 0) != 0;
                            s.optimize_grass_snow = SendMessageW(GetDlgItem(hwnd, ST_CHK_OPT_GRASS_SNOW), BM_GETCHECK_M, 0, 0) != 0;
                            s.optimize_distant_foliage = SendMessageW(GetDlgItem(hwnd, ST_CHK_OPT_FOLIAGE), BM_GETCHECK_M, 0, 0) != 0;
                            s.remove_sealed_cavities = SendMessageW(GetDlgItem(hwnd, ST_CHK_SEALED_CAVITIES), BM_GETCHECK_M, 0, 0) != 0;
                            let fol_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_FOLIAGE_DIST), CB_GETCURSEL, 0, 0);
                            s.foliage_distance_blocks = match fol_sel {
                                1 => 64,
                                2 => 96,
                                3 => 128,
                                4 => 160,
                                5 => 192,
                                _ => 0,
                            };
                            if let Ok(v) = read_ctrl_text(hwnd, ST_EDIT_AO).trim().replace(',', ".").parse::<f32>() {
                                s.ao_strength = v.clamp(0.0, 2.0);
                            }
                            if let Ok(v) = read_ctrl_text(hwnd, ST_EDIT_BRIGHT).trim().replace(',', ".").parse::<f32>() {
                                s.brightness = v.clamp(0.4, 2.0);
                            }
                            if let Ok(v) = read_ctrl_text(hwnd, ST_EDIT_SAT).trim().replace(',', ".").parse::<f32>() {
                                s.saturation = v.clamp(0.0, 2.0);
                            }
                            let sp_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_SPAWN), CB_GETCURSEL, 0, 0);
                            s.spawn.mode = match sp_sel {
                                1 => SpawnMode::WorldSpawn,
                                2 => SpawnMode::RegionCenter,
                                3 => SpawnMode::AutoSafe,
                                4 => SpawnMode::Custom,
                                5 => SpawnMode::MapPick,
                                _ => SpawnMode::PlayerLast,
                            };
                            if let (Ok(x), Ok(y), Ok(z)) = (
                                read_ctrl_text(hwnd, ST_EDIT_SP_X).trim().parse::<f64>(),
                                read_ctrl_text(hwnd, ST_EDIT_SP_Y).trim().parse::<f64>(),
                                read_ctrl_text(hwnd, ST_EDIT_SP_Z).trim().parse::<f64>(),
                            ) {
                                s.spawn.custom_mc = Some([x, y, z]);
                            }
                            if let Ok(yaw) = read_ctrl_text(hwnd, ST_EDIT_SP_YAW).trim().parse::<f32>() {
                                s.spawn.yaw = yaw;
                            }
                            s.chunk_size_override = read_ctrl_text(hwnd, ST_EDIT_CHUNK_SZ).trim().parse().unwrap_or(0);
                            s.vertical_chunk_size = read_ctrl_text(hwnd, ST_EDIT_VERT_CHUNK).trim().parse().unwrap_or(0);
                            s.max_workers_override = read_ctrl_text(hwnd, ST_EDIT_WORKERS).trim().parse().unwrap_or(0);
                            s.max_convex_override = read_ctrl_text(hwnd, ST_EDIT_MAX_CONVEX).trim().parse().unwrap_or(0);
                            let prof_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_PROFILE), CB_GETCURSEL, 0, 0);
                            s.optimization_profile = match prof_sel {
                                1 => "quality",
                                2 => "balanced",
                                3 => "large-world",
                                4 => "advanced",
                                _ => "auto",
                            }.to_string();
                            let wat_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_WATER_MODE), CB_GETCURSEL, 0, 0);
                            s.water_mode = match wat_sel {
                                1 => "hybrid",
                                2 => "runtime",
                                3 => "native",
                                _ => "auto",
                            }.to_string();
                            let fq_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_FOLIAGE_QUAL), CB_GETCURSEL, 0, 0);
                            s.foliage_quality = if fq_sel == 1 { "fast" } else { "fancy" }.to_string();
                            let terrain_sel = SendMessageW(GetDlgItem(hwnd, ST_COMBO_TERRAIN_MODE), CB_GETCURSEL, 0, 0);
                            if let Some(&(mode, _, _)) = TERRAIN_MODES.get(terrain_sel as usize) {
                                s.terrain_mode = mode;
                            }
                            s.full_height = SendMessageW(GetDlgItem(hwnd, ST_CHK_FULL_HEIGHT), BM_GETCHECK_M, 0, 0) != 0;
                            s.seal_cut_boundaries = SendMessageW(GetDlgItem(hwnd, ST_CHK_SEAL_CUT), BM_GETCHECK_M, 0, 0) != 0;
                            s.multi_map = SendMessageW(GetDlgItem(hwnd, ST_CHK_MULTI_MAP), BM_GETCHECK_M, 0, 0) != 0;
                            s.project_dirty = true;
                            st.settings = s.clone();
                            updated = Some(s);
                        }
                    }
                }
                if let Some(new_s) = updated {
                    if let Some(lock) = STUDIO_STATE.get() {
                        if let Ok(g) = lock.lock() {
                            if let Some(ref st) = *g {
                                if let Some(ref cb) = st.on_apply {
                                    cb(new_s);
                                }
                            }
                        }
                    }
                }
                DestroyWindow(hwnd);
                return 0;
            }
            0
        }
        WM_KEYDOWN => {
            if wparam == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE as usize {
                DestroyWindow(hwnd);
                return 0;
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            if let Some(lock) = STUDIO_STATE.get() {
                if let Ok(mut g) = lock.lock() {
                    *g = None;
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn sync_y_inputs(hwnd: HWND, min_y: i32, max_y: i32) {
    set_ctrl_text(hwnd, MAP_ID_EDIT_MINY, &min_y.to_string());
    set_ctrl_text(hwnd, MAP_ID_EDIT_MAXY, &max_y.to_string());
}
