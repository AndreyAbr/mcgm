//! Native Win32 visual editor for Block Filters, Replacements, Mod Selection,
//! and the Block Picker dialog (Win32 Common Controls v6, Segoe UI, 16x16 crisp icons).

use crate::block_catalog::{
    fallback_block_icon_bgra, load_catalog_async, normalize_block_id,
    toggle_preset_with_dependencies, validate_replacement_rule, BlockCatalog,
    ReplacementValidation, BLOCK_ICON_SIZE,
};
use crate::filter::{parse_replacement_rule, BlockFilterConfig, BlockReplacement, FilterPreset};
use crate::gui::{compute_child_window_placement, to_wide, UiLang};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, GetStockObject, InvalidateRect, SetBkMode, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DEFAULT_GUI_FONT, DIB_RGB_COLORS, HBITMAP, HDC, TRANSPARENT,
    WHITE_BRUSH,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ImageList_Add, ImageList_Create, ImageList_Destroy, HIMAGELIST, ILC_COLOR32, LVCFMT_LEFT,
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_IMAGE, LVIF_PARAM, LVIF_TEXT, LVITEMW,
    LVIS_SELECTED, LVM_DELETEALLITEMS, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST,
    LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVNI_SELECTED, LVSIL_SMALL, LVS_EX_CHECKBOXES,
    LVS_EX_FULLROWSELECT, LVS_EX_GRIDLINES, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL,
    NMHDR, NMLISTVIEW, TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL,
    TCN_SELCHANGE, WC_LISTVIEWW, WC_TABCONTROLW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, VK_DELETE, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_APP_CATALOG_READY: u32 = WM_APP + 61;
const BM_GETCHECK_F: u32 = 0x00F0;
const BM_SETCHECK_F: u32 = 0x00F1;
const LVS_SHAREIMAGELISTS_U32: u32 = 0x0040;
const LVN_FIRST_U32: u32 = 0u32.wrapping_sub(100);
const LVN_ITEMCHANGED_U32: u32 = LVN_FIRST_U32.wrapping_sub(1);
const LVN_KEYDOWN_U32: u32 = LVN_FIRST_U32.wrapping_sub(55);
const NM_DBLCLK_U32: u32 = 0u32.wrapping_sub(3);

// Filter editor control IDs
const FLT_TAB: i32 = 5100;
const FLT_CHK_PRESET_BASE: i32 = 5110; // 9 presets
const FLT_LBL_PRESET_HINT: i32 = 5125;

// Tab 1: Exclusions
const FLT_EDIT_EXCL_SEARCH: i32 = 5130;
const FLT_LV_EXCL: i32 = 5131;
const FLT_BTN_EXCL_ADD: i32 = 5132;
const FLT_BTN_EXCL_DEL: i32 = 5133;
const FLT_BTN_EXCL_CLEAR: i32 = 5134;

// Tab 2: Replacements
const FLT_LV_REPL: i32 = 5140;
const FLT_BTN_REPL_ADD: i32 = 5141;
const FLT_BTN_REPL_EDIT: i32 = 5142;
const FLT_BTN_REPL_DEL: i32 = 5143;
const FLT_LBL_REPL_HINT: i32 = 5144;

// Tab 3: Mods & Advanced
const FLT_LBL_MOD_MODE: i32 = 5150;
const FLT_EDIT_MOD_SEARCH: i32 = 5151;
const FLT_BTN_MOD_ALL: i32 = 5152;
const FLT_BTN_MOD_NONE: i32 = 5153;
const FLT_LV_MODS: i32 = 5154;
const FLT_BTN_ADV_TOGGLE: i32 = 5155;
const FLT_LBL_ADV_IDS: i32 = 5156;
const FLT_EDIT_ADV_IDS: i32 = 5157;
const FLT_LBL_ADV_MASKS: i32 = 5158;
const FLT_EDIT_ADV_MASKS: i32 = 5159;
const FLT_LBL_ADV_REPL: i32 = 5160;
const FLT_EDIT_ADV_REPL: i32 = 5161;

// Bottom bar
const FLT_LBL_STATUS: i32 = 5180;
const FLT_BTN_APPLY: i32 = 5181;
const FLT_BTN_CANCEL: i32 = 5182;

// Block Picker dialog control IDs
const PCK_EDIT_SEARCH: i32 = 5201;
const PCK_COMBO_MOD: i32 = 5202;
const PCK_LV_BLOCKS: i32 = 5203;
const PCK_BTN_AIR: i32 = 5204;
const PCK_BTN_OK: i32 = 5205;
const PCK_BTN_CANCEL: i32 = 5206;
const PCK_LBL_INFO: i32 = 5207;

#[repr(C)]
struct LvKeyDown {
    hdr: NMHDR,
    w_vkey: u16,
    flags: u32,
}

const PRESET_DEFS: &[(FilterPreset, &str, &str)] = &[
    (FilterPreset::NoVegetation, "Без растительности", "No vegetation"),
    (FilterPreset::NoWater, "Без воды", "No water"),
    (FilterPreset::NoLava, "Без лавы", "No lava"),
    (FilterPreset::NoSnow, "Без снега", "No snow"),
    (FilterPreset::NoGlass, "Без стекла", "No glass"),
    (FilterPreset::NoBedrock, "Без бедрока", "No bedrock"),
    (FilterPreset::VanillaOnly, "Без модов", "Vanilla blocks only"),
    (FilterPreset::SelectedModsOnly, "Только выбранные моды", "Selected mods only"),
    (FilterPreset::StructuresOnly, "Только постройки", "Structures only"),
];

type FilterApplyCb = Box<dyn Fn(BlockFilterConfig) + Send + Sync>;

struct FilterEditorState {
    hwnd: isize,
    lang: UiLang,
    config: BlockFilterConfig,
    catalog: Option<Arc<BlockCatalog>>,
    img_list: isize,
    icon_index_by_id: Arc<HashMap<String, i32>>,
    fallback_icon_idx: i32,
    active_tab: i32,
    show_advanced: bool,
    suppress_mod_check_events: bool,
    displayed_excl_ids: Vec<String>,
    displayed_mod_ns: Vec<String>,
    on_apply: Option<FilterApplyCb>,
}

static FILTER_STATE: OnceLock<Mutex<Option<FilterEditorState>>> = OnceLock::new();
static FILTER_CLASS_REG: OnceLock<()> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerMode {
    MultiExclude,
    ReplaceFrom,
    ReplaceTo { editing_idx: Option<usize> },
}

type PickerDoneCb = Box<dyn Fn(Vec<String>) + Send + Sync>;

struct PickerState {
    hwnd: isize,
    lang: UiLang,
    mode: PickerMode,
    catalog: Option<Arc<BlockCatalog>>,
    img_list: isize,
    owns_img_list: bool,
    icon_index_by_id: Arc<HashMap<String, i32>>,
    fallback_icon_idx: i32,
    mod_namespaces: Vec<String>, // index 0 = "" ("All mods")
    displayed_block_ids: Vec<String>,
    on_pick: Option<PickerDoneCb>,
}

static PICKER_STATE: OnceLock<Mutex<Option<PickerState>>> = OnceLock::new();
static PICKER_CLASS_REG: OnceLock<()> = OnceLock::new();

unsafe fn get_ui_font(hwnd: HWND) -> *mut std::ffi::c_void {
    let mut owner = GetWindow(hwnd, GW_OWNER);
    while !owner.is_null() {
        let lbl = GetDlgItem(owner, crate::gui::ID_LBL_INSTANCE);
        if !lbl.is_null() {
            let f = SendMessageW(lbl, WM_GETFONT, 0, 0);
            if f != 0 {
                return f as _;
            }
        }
        owner = GetWindow(owner, GW_OWNER);
    }
    GetStockObject(DEFAULT_GUI_FONT)
}

fn read_edit_text(hwnd: HWND, id: i32) -> String {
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
        let copied = GetWindowTextW(ctrl, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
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

unsafe fn create_dib_16(bgra: &[u8]) -> HBITMAP {
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: BLOCK_ICON_SIZE as i32,
        biHeight: -(BLOCK_ICON_SIZE as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(
        std::ptr::null_mut(),
        &bmi,
        DIB_RGB_COLORS,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if !bmp.is_null() && !bits.is_null() && bgra.len() == BLOCK_ICON_SIZE * BLOCK_ICON_SIZE * 4 {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
    }
    bmp
}

unsafe fn build_imagelist_for_catalog(
    cat: &BlockCatalog,
) -> (HIMAGELIST, Arc<HashMap<String, i32>>, i32) {
    let himl = ImageList_Create(
        BLOCK_ICON_SIZE as i32,
        BLOCK_ICON_SIZE as i32,
        ILC_COLOR32,
        64,
        128,
    );
    let mut map = HashMap::new();
    if himl == 0 {
        return (0, Arc::new(map), 0);
    }
    let fb_bmp = create_dib_16(&fallback_block_icon_bgra());
    let fb_idx = if !fb_bmp.is_null() {
        let idx = ImageList_Add(himl, fb_bmp, std::ptr::null_mut());
        DeleteObject(fb_bmp);
        idx.max(0)
    } else {
        0
    };
    for b in &cat.blocks {
        if let Some(ref bgra) = b.icon_bgra {
            let bmp = create_dib_16(bgra);
            if !bmp.is_null() {
                let idx = ImageList_Add(himl, bmp, std::ptr::null_mut());
                DeleteObject(bmp);
                if idx >= 0 {
                    map.insert(b.id.clone(), idx);
                }
            }
        }
    }
    (himl, Arc::new(map), fb_idx)
}

unsafe fn lv_add_column(lv: HWND, col: i32, title: &str, width: i32) {
    let mut wt = to_wide(title);
    let lvc = LVCOLUMNW {
        mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT,
        fmt: LVCFMT_LEFT,
        cx: width,
        pszText: wt.as_mut_ptr(),
        cchTextMax: wt.len() as i32,
        iSubItem: col,
        iImage: 0,
        iOrder: 0,
        cxMin: 0,
        cxDefault: 0,
        cxIdeal: 0,
    };
    SendMessageW(lv, LVM_INSERTCOLUMNW, col as WPARAM, &lvc as *const _ as LPARAM);
}

unsafe fn lv_insert_row(lv: HWND, row: i32, col0: &str, col1: &str, img_idx: i32) {
    let mut w0 = to_wide(col0);
    let item = LVITEMW {
        mask: LVIF_TEXT | LVIF_IMAGE | LVIF_PARAM,
        iItem: row,
        iSubItem: 0,
        state: 0,
        stateMask: 0,
        pszText: w0.as_mut_ptr(),
        cchTextMax: w0.len() as i32,
        iImage: img_idx,
        lParam: row as LPARAM,
        iIndent: 0,
        iGroupId: 0,
        cColumns: 0,
        puColumns: std::ptr::null_mut(),
        piColFmt: std::ptr::null_mut(),
        iGroup: 0,
    };
    let idx = SendMessageW(lv, LVM_INSERTITEMW, 0, &item as *const _ as LPARAM) as i32;
    if idx >= 0 && !col1.is_empty() {
        let mut w1 = to_wide(col1);
        let sub = LVITEMW {
            mask: LVIF_TEXT,
            iItem: idx,
            iSubItem: 1,
            state: 0,
            stateMask: 0,
            pszText: w1.as_mut_ptr(),
            cchTextMax: w1.len() as i32,
            iImage: 0,
            lParam: 0,
            iIndent: 0,
            iGroupId: 0,
            cColumns: 0,
            puColumns: std::ptr::null_mut(),
            piColFmt: std::ptr::null_mut(),
            iGroup: 0,
        };
        SendMessageW(lv, LVM_SETITEMTEXTW, idx as WPARAM, &sub as *const _ as LPARAM);
    }
}

unsafe fn lv_get_selected_indices(lv: HWND) -> Vec<usize> {
    let mut out = Vec::new();
    let mut idx: i32 = -1;
    loop {
        idx = SendMessageW(lv, LVM_GETNEXTITEM, idx as WPARAM, LVNI_SELECTED as LPARAM) as i32;
        if idx < 0 {
            break;
        }
        out.push(idx as usize);
    }
    out
}

unsafe fn lv_set_checked(lv: HWND, row: i32, checked: bool) {
    let state = if checked { 2u32 << 12 } else { 1u32 << 12 };
    let item = LVITEMW {
        mask: 0,
        iItem: row,
        iSubItem: 0,
        state,
        stateMask: 0xF000,
        pszText: std::ptr::null_mut(),
        cchTextMax: 0,
        iImage: 0,
        lParam: 0,
        iIndent: 0,
        iGroupId: 0,
        cColumns: 0,
        puColumns: std::ptr::null_mut(),
        piColFmt: std::ptr::null_mut(),
        iGroup: 0,
    };
    SendMessageW(lv, LVM_SETITEMSTATE, row as WPARAM, &item as *const _ as LPARAM);
}

pub fn open_block_filters_window(
    parent: HWND,
    initial: BlockFilterConfig,
    world_dir: Option<PathBuf>,
    lang: UiLang,
    on_apply: impl Fn(BlockFilterConfig) + Send + Sync + 'static,
) {
    let lock = FILTER_STATE.get_or_init(|| Mutex::new(None));
    let existing = lock.lock().ok().and_then(|g| g.as_ref().map(|s| s.hwnd));
    if let Some(h) = existing {
        if h != 0 && unsafe { IsWindow(h as HWND) } != 0 {
            unsafe {
                ShowWindow(h as HWND, SW_SHOWNORMAL);
                SetForegroundWindow(h as HWND);
            }
            return;
        }
    }

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let cls = to_wide("McgmBlockFiltersClass");
    FILTER_CLASS_REG.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(filter_wnd_proc),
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
        *g = Some(FilterEditorState {
            hwnd: 0,
            lang,
            config: initial,
            catalog: None,
            img_list: 0,
            icon_index_by_id: Arc::new(HashMap::new()),
            fallback_icon_idx: 0,
            active_tab: 0,
            show_advanced: false,
            suppress_mod_check_events: false,
            displayed_excl_ids: Vec::new(),
            displayed_mod_ns: Vec::new(),
            on_apply: Some(Box::new(on_apply)),
        });
    }

    let title = to_wide(if lang == UiLang::Ru {
        "Фильтры и замены"
    } else {
        "Filters and replacements"
    });
    let (wx, wy, ww, wh) = compute_child_window_placement(parent, 680, 520);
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

    populate_filter_editor(hwnd, lang);
    refresh_filter_editor_ui(hwnd);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
    }

    // Load Minecraft + mod block catalog asynchronously so UI never blocks
    let target_hwnd = hwnd as isize;
    load_catalog_async(world_dir, None, move |cat| {
        if let Some(lock) = FILTER_STATE.get() {
            if let Ok(mut g) = lock.lock() {
                if let Some(st) = g.as_mut() {
                    if st.hwnd == target_hwnd {
                        st.catalog = Some(cat);
                        unsafe {
                            PostMessageW(target_hwnd as HWND, WM_APP_CATALOG_READY, 0, 0);
                        }
                    }
                }
            }
        }
    });
}

fn populate_filter_editor(hwnd: HWND, lang: UiLang) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let font = unsafe { get_ui_font(hwnd) };
    let ru = lang == UiLang::Ru;

    let mk = |cls: &str, txt: &str, style: u32, ex: u32, x: i32, y: i32, w: i32, h: i32, id: i32| unsafe {
        let wcls = to_wide(cls);
        let wtxt = to_wide(txt);
        let c = CreateWindowExW(
            ex,
            wcls.as_ptr(),
            wtxt.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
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

    // Native Tab Control
    let tab = unsafe {
        let c = CreateWindowExW(
            0,
            WC_TABCONTROLW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            12,
            10,
            640,
            426,
            hwnd,
            FLT_TAB as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(c, WM_SETFONT, font as WPARAM, 1);
        c
    };
    let tabs: &[&str] = if ru {
        &["Быстрые фильтры", "Исключение блоков", "Замена блоков", "Моды и правила"]
    } else {
        &["Quick filters", "Exclude blocks", "Replace blocks", "Mods and rules"]
    };
    for (i, t) in tabs.iter().enumerate() {
        let mut wt = to_wide(t);
        let item = TCITEMW {
            mask: TCIF_TEXT,
            dwState: 0,
            dwStateMask: 0,
            pszText: wt.as_mut_ptr(),
            cchTextMax: wt.len() as i32,
            iImage: -1,
            lParam: 0,
        };
        unsafe { SendMessageW(tab, TCM_INSERTITEMW, i, &item as *const _ as LPARAM) };
    }
    unsafe { SendMessageW(tab, TCM_SETCURSEL, 0, 0) };

    // --- Tab 0: Quick filters ---
    for (i, &(_, l_ru, l_en)) in PRESET_DEFS.iter().enumerate() {
        let col = (i % 2) as i32;
        let row = (i / 2) as i32;
        mk(
            "BUTTON",
            if ru { l_ru } else { l_en },
            BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
            0,
            30 + col * 290,
            52 + row * 32,
            275,
            24,
            FLT_CHK_PRESET_BASE + i as i32,
        );
    }
    mk("STATIC", "", 0, 0, 30, 224, 600, 44, FLT_LBL_PRESET_HINT);

    // --- Tab 1: Exclude blocks ---
    mk(
        "EDIT",
        "",
        ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        28,
        48,
        360,
        24,
        FLT_EDIT_EXCL_SEARCH,
    );
    mk("BUTTON", if ru { "Добавить…" } else { "Add…" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 396, 47, 94, 26, FLT_BTN_EXCL_ADD);
    mk("BUTTON", if ru { "Удалить" } else { "Remove" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 496, 47, 72, 26, FLT_BTN_EXCL_DEL);
    mk("BUTTON", if ru { "Очистить" } else { "Clear" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 574, 47, 64, 26, FLT_BTN_EXCL_CLEAR);

    unsafe {
        let lv = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS_U32,
            28,
            80,
            610,
            340,
            hwnd,
            FLT_LV_EXCL as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(lv, WM_SETFONT, font as WPARAM, 1);
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as LPARAM,
        );
        lv_add_column(lv, 0, if ru { "Блок" } else { "Block" }, 300);
        lv_add_column(lv, 1, "ID", 285);
    };

    // --- Tab 2: Replace blocks ---
    mk("BUTTON", if ru { "Добавить…" } else { "Add…" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 28, 47, 100, 26, FLT_BTN_REPL_ADD);
    mk("BUTTON", if ru { "Изменить…" } else { "Edit…" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 134, 47, 100, 26, FLT_BTN_REPL_EDIT);
    mk("BUTTON", if ru { "Удалить" } else { "Remove" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 240, 47, 88, 26, FLT_BTN_REPL_DEL);
    mk(
        "STATIC",
        if ru {
            "Двойной щелчок изменяет правило, Delete удаляет выбранную строку."
        } else {
            "Double-click to edit a rule, press Delete to remove the selected row."
        },
        0,
        0,
        28,
        400,
        610,
        20,
        FLT_LBL_REPL_HINT,
    );
    unsafe {
        let lv = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS | LVS_SINGLESEL | LVS_SHAREIMAGELISTS_U32,
            28,
            80,
            610,
            314,
            hwnd,
            FLT_LV_REPL as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(lv, WM_SETFONT, font as WPARAM, 1);
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as LPARAM,
        );
        lv_add_column(lv, 0, if ru { "Исходный блок" } else { "Source block" }, 295);
        lv_add_column(lv, 1, if ru { "Заменить на" } else { "Replace with" }, 290);
    };

    // --- Tab 3: Mods & collapsible Advanced rules ---
    mk("STATIC", "", 0, 0, 28, 46, 610, 18, FLT_LBL_MOD_MODE);
    mk(
        "EDIT",
        "",
        ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        28,
        68,
        390,
        24,
        FLT_EDIT_MOD_SEARCH,
    );
    mk("BUTTON", if ru { "Выбрать все" } else { "Select all" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 426, 67, 102, 26, FLT_BTN_MOD_ALL);
    mk("BUTTON", if ru { "Снять все" } else { "Clear all" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 534, 67, 104, 26, FLT_BTN_MOD_NONE);

    unsafe {
        let lv = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS_U32,
            28,
            98,
            610,
            280,
            hwnd,
            FLT_LV_MODS as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(lv, WM_SETFONT, font as WPARAM, 1);
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as LPARAM,
        );
        lv_add_column(lv, 0, if ru { "Мод" } else { "Mod" }, 340);
        lv_add_column(lv, 1, "Namespace", 245);
    };

    mk(
        "BUTTON",
        if ru { "▸ Расширенные правила" } else { "▸ Advanced rules" },
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        28,
        388,
        210,
        26,
        FLT_BTN_ADV_TOGGLE,
    );
    mk("STATIC", if ru { "ID блоков:" } else { "Block IDs:" }, 0, 0, 28, 300, 110, 18, FLT_LBL_ADV_IDS);
    mk("EDIT", "", ES_AUTOHSCROLL as u32 | WS_TABSTOP, WS_EX_CLIENTEDGE, 142, 297, 496, 22, FLT_EDIT_ADV_IDS);
    mk("STATIC", if ru { "Маски (*):" } else { "Masks (*):" }, 0, 0, 28, 330, 110, 18, FLT_LBL_ADV_MASKS);
    mk("EDIT", "", ES_AUTOHSCROLL as u32 | WS_TABSTOP, WS_EX_CLIENTEDGE, 142, 327, 496, 22, FLT_EDIT_ADV_MASKS);
    mk("STATIC", if ru { "Правила (a -> b):" } else { "Rules (a -> b):" }, 0, 0, 28, 360, 110, 18, FLT_LBL_ADV_REPL);
    mk("EDIT", "", ES_AUTOHSCROLL as u32 | WS_TABSTOP, WS_EX_CLIENTEDGE, 142, 357, 496, 22, FLT_EDIT_ADV_REPL);

    // Bottom status + OK / Cancel
    mk(
        "STATIC",
        if ru { "Загрузка каталога блоков…" } else { "Loading block catalog…" },
        0,
        0,
        14,
        452,
        410,
        20,
        FLT_LBL_STATUS,
    );
    mk("BUTTON", if ru { "Применить" } else { "Apply" }, BS_DEFPUSHBUTTON as u32 | WS_TABSTOP, 0, 444, 446, 100, 28, FLT_BTN_APPLY);
    mk("BUTTON", if ru { "Отмена" } else { "Cancel" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 552, 446, 100, 28, FLT_BTN_CANCEL);
}

fn update_tab_visibility(hwnd: HWND) {
    let (tab, show_adv, ru) = match FILTER_STATE.get().and_then(|l| l.lock().ok()) {
        Some(g) => match g.as_ref() {
            Some(st) => (st.active_tab, st.show_advanced, st.lang == UiLang::Ru),
            None => return,
        },
        None => return,
    };
    let show = |id: i32, vis: bool| unsafe {
        let c = GetDlgItem(hwnd, id);
        if !c.is_null() {
            ShowWindow(c, if vis { SW_SHOW } else { SW_HIDE });
        }
    };

    for i in 0..PRESET_DEFS.len() {
        show(FLT_CHK_PRESET_BASE + i as i32, tab == 0);
    }
    show(FLT_LBL_PRESET_HINT, tab == 0);

    for id in [FLT_EDIT_EXCL_SEARCH, FLT_LV_EXCL, FLT_BTN_EXCL_ADD, FLT_BTN_EXCL_DEL, FLT_BTN_EXCL_CLEAR] {
        show(id, tab == 1);
    }

    for id in [FLT_LV_REPL, FLT_BTN_REPL_ADD, FLT_BTN_REPL_EDIT, FLT_BTN_REPL_DEL, FLT_LBL_REPL_HINT] {
        show(id, tab == 2);
    }

    for id in [FLT_LBL_MOD_MODE, FLT_EDIT_MOD_SEARCH, FLT_BTN_MOD_ALL, FLT_BTN_MOD_NONE, FLT_LV_MODS, FLT_BTN_ADV_TOGGLE] {
        show(id, tab == 3);
    }
    for id in [FLT_LBL_ADV_IDS, FLT_EDIT_ADV_IDS, FLT_LBL_ADV_MASKS, FLT_EDIT_ADV_MASKS, FLT_LBL_ADV_REPL, FLT_EDIT_ADV_REPL] {
        show(id, tab == 3 && show_adv);
    }

    if tab == 3 {
        unsafe {
            let lv = GetDlgItem(hwnd, FLT_LV_MODS);
            let btn = GetDlgItem(hwnd, FLT_BTN_ADV_TOGGLE);
            if !lv.is_null() {
                MoveWindow(lv, 28, 98, 610, if show_adv { 156 } else { 280 }, 1);
            }
            if !btn.is_null() {
                MoveWindow(btn, 28, if show_adv { 262 } else { 388 }, 210, 26, 1);
                let txt = if show_adv {
                    if ru { "▾ Расширенные правила" } else { "▾ Advanced rules" }
                } else if ru {
                    "▸ Расширенные правила"
                } else {
                    "▸ Advanced rules"
                };
                let w = to_wide(txt);
                SetWindowTextW(btn, w.as_ptr());
            }
        }
    }
}

fn sync_advanced_fields_from_config(hwnd: HWND) {
    let cfg = match FILTER_STATE.get().and_then(|l| l.lock().ok()) {
        Some(g) => match g.as_ref() {
            Some(st) => st.config.clone(),
            None => return,
        },
        None => return,
    };
    set_ctrl_text(hwnd, FLT_EDIT_ADV_IDS, &cfg.exclude_ids.join(", "));
    set_ctrl_text(hwnd, FLT_EDIT_ADV_MASKS, &cfg.exclude_masks.join(", "));
    let rep = cfg
        .replacements
        .iter()
        .map(|r| format!("{} -> {}", r.from, r.to))
        .collect::<Vec<_>>()
        .join("; ");
    set_ctrl_text(hwnd, FLT_EDIT_ADV_REPL, &rep);
}

fn pull_advanced_fields_into_config(hwnd: HWND) {
    let ids_raw = read_edit_text(hwnd, FLT_EDIT_ADV_IDS);
    let masks_raw = read_edit_text(hwnd, FLT_EDIT_ADV_MASKS);
    let repl_raw = read_edit_text(hwnd, FLT_EDIT_ADV_REPL);

    let split_csv = |s: &str| -> Vec<String> {
        s.split([',', ';'])
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let mut repls = Vec::new();
    for item in repl_raw.split([';', '\n']) {
        let t = item.trim();
        if !t.is_empty() {
            if let Ok(r) = parse_replacement_rule(t) {
                repls.push(r);
            }
        }
    }
    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                st.config.exclude_ids = split_csv(&ids_raw);
                st.config.exclude_masks = split_csv(&masks_raw);
                st.config.replacements = repls;
            }
        }
    }
}

fn refresh_exclusions_list_ui(
    hwnd: HWND,
    cfg: &BlockFilterConfig,
    cat_opt: Option<&crate::block_catalog::BlockCatalog>,
    lang: UiLang,
    img_idx_map: &HashMap<String, i32>,
    fb_idx: i32,
) -> Vec<String> {
    let q_excl = read_edit_text(hwnd, FLT_EDIT_EXCL_SEARCH).trim().to_lowercase();
    let mut shown_excl = Vec::new();
    unsafe {
        let lv = GetDlgItem(hwnd, FLT_LV_EXCL);
        if !lv.is_null() {
            SendMessageW(lv, WM_SETREDRAW, 0, 0);
            SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
            for raw_id in &cfg.exclude_ids {
                let norm = normalize_block_id(raw_id);
                let name = cat_opt
                    .map(|c| c.display_name_for(&norm, lang))
                    .unwrap_or_else(|| crate::block_catalog::humanize_block_id(&norm));
                if !q_excl.is_empty()
                    && !norm.to_lowercase().contains(&q_excl)
                    && !name.to_lowercase().contains(&q_excl)
                {
                    continue;
                }
                let img = img_idx_map.get(&norm).copied().unwrap_or(fb_idx);
                let row = shown_excl.len() as i32;
                lv_insert_row(lv, row, &name, &norm, img);
                shown_excl.push(raw_id.clone());
            }
            SendMessageW(lv, WM_SETREDRAW, 1, 0);
            InvalidateRect(lv, std::ptr::null(), 1);
        }
    }
    shown_excl
}

fn refresh_mods_list_ui(
    hwnd: HWND,
    cfg: &BlockFilterConfig,
    cat_opt: Option<&crate::block_catalog::BlockCatalog>,
) -> Vec<String> {
    let selected_only = cfg.presets.contains(&FilterPreset::SelectedModsOnly);
    let q_mod = read_edit_text(hwnd, FLT_EDIT_MOD_SEARCH).trim().to_lowercase();
    let checked_set: HashSet<String> = if selected_only {
        cfg.include_namespaces.iter().map(|s| s.to_lowercase()).collect()
    } else {
        cfg.exclude_namespaces.iter().map(|s| s.to_lowercase()).collect()
    };

    let mut shown_mods = Vec::new();
    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                st.suppress_mod_check_events = true;
            }
        }
    }
    unsafe {
        let lv = GetDlgItem(hwnd, FLT_LV_MODS);
        if !lv.is_null() {
            SendMessageW(lv, WM_SETREDRAW, 0, 0);
            SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
            if let Some(cat) = cat_opt {
                for m in &cat.mods {
                    if m.namespace == "minecraft" {
                        continue;
                    }
                    if !q_mod.is_empty()
                        && !m.namespace.to_lowercase().contains(&q_mod)
                        && !m.display_name.to_lowercase().contains(&q_mod)
                    {
                        continue;
                    }
                    let row = shown_mods.len() as i32;
                    let title = format!("{} ({})", m.display_name, m.block_count);
                    lv_insert_row(lv, row, &title, &m.namespace, -1);
                    lv_set_checked(lv, row, checked_set.contains(&m.namespace.to_lowercase()));
                    shown_mods.push(m.namespace.clone());
                }
            }
            // Also show any namespaces from saved config that aren't in the current mods folder
            for ns in &checked_set {
                if ns != "minecraft" && !shown_mods.iter().any(|x| x.eq_ignore_ascii_case(ns)) {
                    if !q_mod.is_empty() && !ns.contains(&q_mod) {
                        continue;
                    }
                    let row = shown_mods.len() as i32;
                    lv_insert_row(lv, row, ns, ns, -1);
                    lv_set_checked(lv, row, true);
                    shown_mods.push(ns.clone());
                }
            }
            SendMessageW(lv, WM_SETREDRAW, 1, 0);
            InvalidateRect(lv, std::ptr::null(), 1);
        }
    }
    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                st.suppress_mod_check_events = false;
            }
        }
    }
    shown_mods
}

fn refresh_filter_editor_ui(hwnd: HWND) {
    update_tab_visibility(hwnd);

    let (lang, cfg, cat_opt, img_idx_map, fb_idx) = match FILTER_STATE.get().and_then(|l| l.lock().ok()) {
        Some(g) => match g.as_ref() {
            Some(st) => (
                st.lang,
                st.config.clone(),
                st.catalog.clone(),
                st.icon_index_by_id.clone(),
                st.fallback_icon_idx,
            ),
            None => return,
        },
        None => return,
    };
    let ru = lang == UiLang::Ru;

    // 1. Quick filter checkboxes + hint
    for (i, &(preset, _, _)) in PRESET_DEFS.iter().enumerate() {
        let c = unsafe { GetDlgItem(hwnd, FLT_CHK_PRESET_BASE + i as i32) };
        if !c.is_null() {
            let chk = usize::from(cfg.presets.contains(&preset));
            unsafe { SendMessageW(c, BM_SETCHECK_F, chk, 0) };
        }
    }
    let hint = if cfg.presets.contains(&FilterPreset::SelectedModsOnly) && cfg.include_namespaces.is_empty() {
        if ru {
            "Режим «Только выбранные моды» включён, но моды не отмечены. Откройте вкладку «Моды и правила» и выберите нужные моды."
        } else {
            "Selected mods only is enabled, but no mods are checked yet. Open Mods and rules to choose mods."
        }
    } else if cfg.presets.contains(&FilterPreset::VanillaOnly) {
        if ru {
            "Включён режим «Без модов»: в экспорт попадут только блоки из стандартного Minecraft."
        } else {
            "Vanilla blocks only is enabled: modded blocks will be excluded from export."
        }
    } else {
        ""
    };
    set_ctrl_text(hwnd, FLT_LBL_PRESET_HINT, hint);

    // 2. Exclusions ListView
    let shown_excl = refresh_exclusions_list_ui(
        hwnd,
        &cfg,
        cat_opt.as_deref(),
        lang,
        img_idx_map.as_ref(),
        fb_idx,
    );

    // 3. Replacements ListView
    unsafe {
        let lv = GetDlgItem(hwnd, FLT_LV_REPL);
        if !lv.is_null() {
            SendMessageW(lv, WM_SETREDRAW, 0, 0);
            SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
            for (i, rule) in cfg.replacements.iter().enumerate() {
                let fn_norm = normalize_block_id(&rule.from);
                let tn_norm = normalize_block_id(&rule.to);
                let from_lbl = cat_opt
                    .as_ref()
                    .map(|c| c.display_name_for(&fn_norm, lang))
                    .unwrap_or_else(|| crate::block_catalog::humanize_block_id(&fn_norm));
                let to_lbl = cat_opt
                    .as_ref()
                    .map(|c| c.display_name_for(&tn_norm, lang))
                    .unwrap_or_else(|| crate::block_catalog::humanize_block_id(&tn_norm));
                let img = img_idx_map.get(&fn_norm).copied().unwrap_or(fb_idx);
                lv_insert_row(lv, i as i32, &from_lbl, &to_lbl, img);
            }
            SendMessageW(lv, WM_SETREDRAW, 1, 0);
            InvalidateRect(lv, std::ptr::null(), 1);
        }
    }

    // 4. Mods ListView
    let selected_only = cfg.presets.contains(&FilterPreset::SelectedModsOnly);
    let mod_mode_lbl = if selected_only {
        if ru {
            "Отметьте моды, блоки которых нужно ОСТАВИТЬ в экспорте:"
        } else {
            "Check the mods whose blocks should be KEPT in the export:"
        }
    } else if ru {
        "Отметьте моды, блоки которых нужно ИСКЛЮЧИТЬ из экспорта:"
    } else {
        "Check the mods whose blocks should be EXCLUDED from the export:"
    };
    set_ctrl_text(hwnd, FLT_LBL_MOD_MODE, mod_mode_lbl);

    let shown_mods = refresh_mods_list_ui(hwnd, &cfg, cat_opt.as_deref());
    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                st.displayed_excl_ids = shown_excl;
                st.displayed_mod_ns = shown_mods;
            }
        }
    }

    sync_advanced_fields_from_config(hwnd);

    let status_txt = if let Some(ref cat) = cat_opt {
        if ru {
            format!("В каталоге {} блоков, {} модов", cat.blocks.len(), cat.mods.len().saturating_sub(1))
        } else {
            format!("{} blocks, {} mods in catalog", cat.blocks.len(), cat.mods.len().saturating_sub(1))
        }
    } else if ru {
        "Загрузка каталога блоков…".to_string()
    } else {
        "Loading block catalog…".to_string()
    };
    set_ctrl_text(hwnd, FLT_LBL_STATUS, &status_txt);
}

fn delete_selected_exclusions(hwnd: HWND) {
    let lv = unsafe { GetDlgItem(hwnd, FLT_LV_EXCL) };
    if lv.is_null() {
        return;
    }
    let sel = unsafe { lv_get_selected_indices(lv) };
    if sel.is_empty() {
        return;
    }
    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                let to_remove: HashSet<String> = sel
                    .iter()
                    .filter_map(|&i| st.displayed_excl_ids.get(i).cloned())
                    .collect();
                st.config.exclude_ids.retain(|id| !to_remove.contains(id));
            }
        }
    }
    refresh_filter_editor_ui(hwnd);
}

fn delete_selected_replacement(hwnd: HWND) {
    let lv = unsafe { GetDlgItem(hwnd, FLT_LV_REPL) };
    if lv.is_null() {
        return;
    }
    let sel = unsafe { lv_get_selected_indices(lv) };
    let Some(&idx) = sel.first() else {
        return;
    };
    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                if idx < st.config.replacements.len() {
                    st.config.replacements.remove(idx);
                }
            }
        }
    }
    refresh_filter_editor_ui(hwnd);
}

fn start_replacement_flow(hwnd: HWND, editing_idx: Option<usize>) {
    let (lang, cat) = match FILTER_STATE.get().and_then(|l| l.lock().ok()) {
        Some(g) => match g.as_ref() {
            Some(st) => (st.lang, st.catalog.clone()),
            None => return,
        },
        None => return,
    };
    let parent_isize = hwnd as isize;
    open_block_picker_window(hwnd, PickerMode::ReplaceFrom, cat.clone(), lang, move |picked_from| {
        let Some(from_id) = picked_from.into_iter().next() else {
            return;
        };
        let parent_h = parent_isize as HWND;
        let cat2 = cat.clone();
        open_block_picker_window(
            parent_h,
            PickerMode::ReplaceTo { editing_idx },
            cat2,
            lang,
            move |picked_to| {
                let Some(to_id) = picked_to.into_iter().next() else {
                    return;
                };
                apply_replacement_rule_with_validation(parent_isize as HWND, &from_id, &to_id, editing_idx, lang);
            },
        );
    });
}

fn apply_replacement_rule_with_validation(
    hwnd: HWND,
    from_id: &str,
    to_id: &str,
    editing_idx: Option<usize>,
    lang: UiLang,
) {
    let ru = lang == UiLang::Ru;
    let warn_box = |msg: &str| unsafe {
        let wm = to_wide(msg);
        let wt = to_wide(if ru { "Проверка правила" } else { "Rule check" });
        MessageBoxW(hwnd, wm.as_ptr(), wt.as_ptr(), MB_OK | MB_ICONWARNING);
    };

    let validation = FILTER_STATE
        .get()
        .and_then(|l| l.lock().ok())
        .and_then(|g| {
            g.as_ref()
                .map(|st| validate_replacement_rule(from_id, to_id, &st.config.replacements, editing_idx))
        })
        .unwrap_or(ReplacementValidation::Empty);

    match validation {
        ReplacementValidation::Empty => return,
        ReplacementValidation::SameBlock => {
            warn_box(if ru {
                "Нельзя заменить блок на самого себя."
            } else {
                "A block cannot be replaced with itself."
            });
            return;
        }
        ReplacementValidation::ConflictingCycle(other) => {
            let msg = if ru {
                format!("Обнаружена конфликтующая циклическая замена с правилом ({}).", other)
            } else {
                format!("Conflicting cyclic replacement with existing rule ({}).", other)
            };
            warn_box(&msg);
            return;
        }
        ReplacementValidation::DuplicateSource(dup_idx) => {
            let msg = if ru {
                "Для этого исходного блока уже есть правило замены. Обновить его?"
            } else {
                "A replacement rule already exists for this source block. Update it?"
            };
            let wm = to_wide(msg);
            let wt = to_wide(if ru { "Дубликат правила" } else { "Duplicate rule" });
            let ans = unsafe { MessageBoxW(hwnd, wm.as_ptr(), wt.as_ptr(), MB_YESNO | MB_ICONQUESTION) };
            if ans != IDYES {
                return;
            }
            if let Some(lock) = FILTER_STATE.get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(st) = g.as_mut() {
                        if dup_idx < st.config.replacements.len() {
                            st.config.replacements[dup_idx].to = normalize_block_id(to_id);
                        }
                    }
                }
            }
            refresh_filter_editor_ui(hwnd);
            return;
        }
        ReplacementValidation::Ok => {}
    }

    if let Some(lock) = FILTER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                let rule = BlockReplacement {
                    from: normalize_block_id(from_id),
                    to: normalize_block_id(to_id),
                };
                if let Some(idx) = editing_idx {
                    if idx < st.config.replacements.len() {
                        st.config.replacements[idx] = rule;
                    }
                } else {
                    st.config.replacements.push(rule);
                }
            }
        }
    }
    refresh_filter_editor_ui(hwnd);
}

unsafe extern "system" fn filter_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = wparam as HDC;
            SetBkMode(hdc, TRANSPARENT as i32);
            return GetStockObject(WHITE_BRUSH) as LRESULT;
        }
        WM_APP_CATALOG_READY => {
            let mut ready_cat: Option<Arc<BlockCatalog>> = None;
            if let Some(lock) = FILTER_STATE.get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(st) = g.as_mut() {
                        if let Some(ref cat) = st.catalog {
                            ready_cat = Some(Arc::clone(cat));
                            let old_himl = st.img_list;
                            let (himl, map, fb) = build_imagelist_for_catalog(cat);
                            st.img_list = himl;
                            st.icon_index_by_id = map;
                            st.fallback_icon_idx = fb;
                            for lv_id in [FLT_LV_EXCL, FLT_LV_REPL] {
                                let lv = GetDlgItem(hwnd, lv_id);
                                if !lv.is_null() {
                                    SendMessageW(lv, LVM_SETIMAGELIST, LVSIL_SMALL as WPARAM, himl as LPARAM);
                                }
                            }
                            if old_himl != 0 {
                                ImageList_Destroy(old_himl as HIMAGELIST);
                            }
                        }
                    }
                }
            }
            refresh_filter_editor_ui(hwnd);
            // If Block Picker is already open while catalog finished loading, populate it immediately
            if let Some(cat) = ready_cat {
                let pck_hwnd = PICKER_STATE
                    .get()
                    .and_then(|l| l.lock().ok())
                    .and_then(|mut g| {
                        g.as_mut().map(|st| {
                            st.catalog = Some(Arc::clone(&cat));
                            st.hwnd
                        })
                    })
                    .unwrap_or(0);
                if pck_hwnd != 0 && IsWindow(pck_hwnd as HWND) != 0 {
                    attach_picker_catalog(pck_hwnd as HWND, &cat);
                    refresh_picker_list(pck_hwnd as HWND);
                }
            }
            return 0;
        }
        WM_NOTIFY => {
            if lparam != 0 {
                let hdr = &*(lparam as *const NMHDR);
                if hdr.idFrom == FLT_TAB as usize && hdr.code == TCN_SELCHANGE {
                    let sel = SendMessageW(hdr.hwndFrom, TCM_GETCURSEL, 0, 0) as i32;
                    if let Some(lock) = FILTER_STATE.get() {
                        if let Ok(mut g) = lock.lock() {
                            if let Some(st) = g.as_mut() {
                                if st.active_tab == 3 && st.show_advanced {
                                    drop(g);
                                    pull_advanced_fields_into_config(hwnd);
                                    if let Ok(mut g2) = lock.lock() {
                                        if let Some(st2) = g2.as_mut() {
                                            st2.active_tab = sel;
                                        }
                                    }
                                } else {
                                    st.active_tab = sel;
                                }
                            }
                        }
                    }
                    refresh_filter_editor_ui(hwnd);
                    return 0;
                }
                if hdr.idFrom == FLT_LV_EXCL as usize && hdr.code == LVN_KEYDOWN_U32 {
                    let kd = &*(lparam as *const LvKeyDown);
                    if kd.w_vkey == VK_DELETE {
                        delete_selected_exclusions(hwnd);
                        return 0;
                    }
                }
                if hdr.idFrom == FLT_LV_REPL as usize {
                    if hdr.code == LVN_KEYDOWN_U32 {
                        let kd = &*(lparam as *const LvKeyDown);
                        if kd.w_vkey == VK_DELETE {
                            delete_selected_replacement(hwnd);
                            return 0;
                        }
                    } else if hdr.code == NM_DBLCLK_U32 {
                        let lv = GetDlgItem(hwnd, FLT_LV_REPL);
                        let sel = lv_get_selected_indices(lv);
                        if let Some(&idx) = sel.first() {
                            start_replacement_flow(hwnd, Some(idx));
                        }
                        return 0;
                    }
                }
                if hdr.idFrom == FLT_LV_MODS as usize && hdr.code == LVN_ITEMCHANGED_U32 {
                    let nmlv = &*(lparam as *const NMLISTVIEW);
                    let old_chk = (nmlv.uOldState >> 12) & 0x3;
                    let new_chk = (nmlv.uNewState >> 12) & 0x3;
                    if old_chk != new_chk && new_chk != 0 {
                        let is_checked = new_chk == 2;
                        let row = nmlv.iItem as usize;
                        if let Some(lock) = FILTER_STATE.get() {
                            if let Ok(mut g) = lock.lock() {
                                if let Some(st) = g.as_mut() {
                                    if !st.suppress_mod_check_events {
                                        if let Some(ns) = st.displayed_mod_ns.get(row).cloned() {
                                            let selected_only = st
                                                .config
                                                .presets
                                                .contains(&FilterPreset::SelectedModsOnly);
                                            let list = if selected_only {
                                                &mut st.config.include_namespaces
                                            } else {
                                                &mut st.config.exclude_namespaces
                                            };
                                            list.retain(|x| !x.eq_ignore_ascii_case(&ns));
                                            if is_checked {
                                                list.push(ns);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return 0;
                }
            }
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as i32;
            let code = ((wparam >> 16) & 0xFFFF) as u32;

            if id == FLT_BTN_CANCEL || (id == IDCANCEL && code == 0) {
                DestroyWindow(hwnd);
                return 0;
            }
            if id == FLT_BTN_APPLY {
                let show_adv = FILTER_STATE
                    .get()
                    .and_then(|l| l.lock().ok())
                    .and_then(|g| g.as_ref().map(|s| s.show_advanced))
                    .unwrap_or(false);
                if show_adv {
                    pull_advanced_fields_into_config(hwnd);
                }
                let final_cfg = FILTER_STATE
                    .get()
                    .and_then(|l| l.lock().ok())
                    .and_then(|g| g.as_ref().map(|s| s.config.clone()));
                if let Some(cfg) = final_cfg {
                    if let Some(lock) = FILTER_STATE.get() {
                        if let Ok(g) = lock.lock() {
                            if let Some(ref st) = *g {
                                if let Some(ref cb) = st.on_apply {
                                    cb(cfg);
                                }
                            }
                        }
                    }
                }
                DestroyWindow(hwnd);
                return 0;
            }

            if (FLT_CHK_PRESET_BASE..FLT_CHK_PRESET_BASE + PRESET_DEFS.len() as i32).contains(&id)
                && code == BN_CLICKED
            {
                let idx = (id - FLT_CHK_PRESET_BASE) as usize;
                let checked = SendMessageW(GetDlgItem(hwnd, id), BM_GETCHECK_F, 0, 0) != 0;
                if let Some(lock) = FILTER_STATE.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            toggle_preset_with_dependencies(
                                &mut st.config.presets,
                                PRESET_DEFS[idx].0,
                                checked,
                            );
                        }
                    }
                }
                refresh_filter_editor_ui(hwnd);
                return 0;
            }

            if id == FLT_EDIT_EXCL_SEARCH && code == EN_CHANGE {
                let st_snapshot = FILTER_STATE.get().and_then(|l| l.lock().ok()).and_then(|g| {
                    g.as_ref().map(|s| {
                        (
                            s.config.clone(),
                            s.catalog.clone(),
                            s.lang,
                            s.icon_index_by_id.clone(),
                            s.fallback_icon_idx,
                        )
                    })
                });
                if let Some((cfg, cat, lang, icon_map, fb_idx)) = st_snapshot {
                    let shown = refresh_exclusions_list_ui(
                        hwnd,
                        &cfg,
                        cat.as_deref(),
                        lang,
                        icon_map.as_ref(),
                        fb_idx,
                    );
                    if let Some(lock) = FILTER_STATE.get() {
                        if let Ok(mut g) = lock.lock() {
                            if let Some(st) = g.as_mut() {
                                st.displayed_excl_ids = shown;
                            }
                        }
                    }
                }
                return 0;
            }
            if id == FLT_EDIT_MOD_SEARCH && code == EN_CHANGE {
                let st_snapshot = FILTER_STATE.get().and_then(|l| l.lock().ok()).and_then(|g| {
                    g.as_ref().map(|s| (s.config.clone(), s.catalog.clone()))
                });
                if let Some((cfg, cat)) = st_snapshot {
                    let shown = refresh_mods_list_ui(hwnd, &cfg, cat.as_deref());
                    if let Some(lock) = FILTER_STATE.get() {
                        if let Ok(mut g) = lock.lock() {
                            if let Some(st) = g.as_mut() {
                                st.displayed_mod_ns = shown;
                            }
                        }
                    }
                }
                return 0;
            }

            if id == FLT_BTN_EXCL_ADD && code == BN_CLICKED {
                let (lang, cat) = match FILTER_STATE.get().and_then(|l| l.lock().ok()) {
                    Some(g) => match g.as_ref() {
                        Some(st) => (st.lang, st.catalog.clone()),
                        None => return 0,
                    },
                    None => return 0,
                };
                let parent_isize = hwnd as isize;
                open_block_picker_window(hwnd, PickerMode::MultiExclude, cat, lang, move |picked| {
                    if let Some(lock) = FILTER_STATE.get() {
                        if let Ok(mut g) = lock.lock() {
                            if let Some(st) = g.as_mut() {
                                for bid in picked {
                                    let norm = normalize_block_id(&bid);
                                    if !norm.is_empty()
                                        && !st.config.exclude_ids.iter().any(|x| normalize_block_id(x) == norm)
                                    {
                                        st.config.exclude_ids.push(norm);
                                    }
                                }
                            }
                        }
                    }
                    refresh_filter_editor_ui(parent_isize as HWND);
                });
                return 0;
            }
            if id == FLT_BTN_EXCL_DEL && code == BN_CLICKED {
                delete_selected_exclusions(hwnd);
                return 0;
            }
            if id == FLT_BTN_EXCL_CLEAR && code == BN_CLICKED {
                if let Some(lock) = FILTER_STATE.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            st.config.exclude_ids.clear();
                        }
                    }
                }
                refresh_filter_editor_ui(hwnd);
                return 0;
            }

            if id == FLT_BTN_REPL_ADD && code == BN_CLICKED {
                start_replacement_flow(hwnd, None);
                return 0;
            }
            if id == FLT_BTN_REPL_EDIT && code == BN_CLICKED {
                let lv = GetDlgItem(hwnd, FLT_LV_REPL);
                let sel = lv_get_selected_indices(lv);
                if let Some(&idx) = sel.first() {
                    start_replacement_flow(hwnd, Some(idx));
                }
                return 0;
            }
            if id == FLT_BTN_REPL_DEL && code == BN_CLICKED {
                delete_selected_replacement(hwnd);
                return 0;
            }

            if (id == FLT_BTN_MOD_ALL || id == FLT_BTN_MOD_NONE) && code == BN_CLICKED {
                let select_all = id == FLT_BTN_MOD_ALL;
                if let Some(lock) = FILTER_STATE.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            let selected_only = st
                                .config
                                .presets
                                .contains(&FilterPreset::SelectedModsOnly);
                            let shown = st.displayed_mod_ns.clone();
                            let list = if selected_only {
                                &mut st.config.include_namespaces
                            } else {
                                &mut st.config.exclude_namespaces
                            };
                            for ns in shown {
                                list.retain(|x| !x.eq_ignore_ascii_case(&ns));
                                if select_all {
                                    list.push(ns);
                                }
                            }
                        }
                    }
                }
                refresh_filter_editor_ui(hwnd);
                return 0;
            }

            if id == FLT_BTN_ADV_TOGGLE && code == BN_CLICKED {
                let was_open = FILTER_STATE
                    .get()
                    .and_then(|l| l.lock().ok())
                    .and_then(|g| g.as_ref().map(|s| s.show_advanced))
                    .unwrap_or(false);
                if was_open {
                    pull_advanced_fields_into_config(hwnd);
                }
                if let Some(lock) = FILTER_STATE.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(st) = g.as_mut() {
                            st.show_advanced = !st.show_advanced;
                        }
                    }
                }
                refresh_filter_editor_ui(hwnd);
                return 0;
            }
        }
        WM_KEYDOWN => {
            if wparam == VK_ESCAPE as usize {
                DestroyWindow(hwnd);
                return 0;
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_DESTROY => {
            if let Some(lock) = FILTER_STATE.get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(mut st) = g.take() {
                        if st.img_list != 0 {
                            ImageList_Destroy(st.img_list as HIMAGELIST);
                            st.img_list = 0;
                        }
                        st.hwnd = 0;
                    }
                }
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// ============================================================================
// Compact Native Block Picker Window ("Выбор блока")
// ============================================================================

fn open_block_picker_window(
    parent: HWND,
    mode: PickerMode,
    catalog: Option<Arc<BlockCatalog>>,
    lang: UiLang,
    on_pick: impl Fn(Vec<String>) + Send + Sync + 'static,
) {
    let lock = PICKER_STATE.get_or_init(|| Mutex::new(None));
    let old_hwnd = lock
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|st| st.hwnd))
        .unwrap_or(0);
    if old_hwnd != 0 && unsafe { IsWindow(old_hwnd as HWND) } != 0 {
        unsafe { DestroyWindow(old_hwnd as HWND) };
    }

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let cls = to_wide("McgmBlockPickerClass");
    PICKER_CLASS_REG.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(picker_wnd_proc),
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

    let ru = lang == UiLang::Ru;
    let title_str = match mode {
        PickerMode::MultiExclude => {
            if ru { "Выбор блока для исключения" } else { "Select blocks to exclude" }
        }
        PickerMode::ReplaceFrom => {
            if ru { "Исходный блок для замены" } else { "Select source block" }
        }
        PickerMode::ReplaceTo { .. } => {
            if ru { "На какой блок заменить" } else { "Select target block" }
        }
    };
    let title = to_wide(title_str);

    if let Ok(mut g) = lock.lock() {
        *g = Some(PickerState {
            hwnd: 0,
            lang,
            mode,
            catalog: catalog.clone(),
            img_list: 0,
            owns_img_list: false,
            icon_index_by_id: Arc::new(HashMap::new()),
            fallback_icon_idx: 0,
            mod_namespaces: vec![String::new()],
            displayed_block_ids: Vec::new(),
            on_pick: Some(Box::new(on_pick)),
        });
    }

    let (wx, wy, ww, wh) = compute_child_window_placement(parent, 540, 440);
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

    populate_picker_controls(hwnd, mode, lang);
    if let Some(cat) = catalog {
        attach_picker_catalog(hwnd, &cat);
    }
    refresh_picker_list(hwnd);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
    }
}

fn populate_picker_controls(hwnd: HWND, mode: PickerMode, lang: UiLang) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let font = unsafe { get_ui_font(hwnd) };
    let ru = lang == UiLang::Ru;

    let mk = |cls: &str, txt: &str, style: u32, ex: u32, x: i32, y: i32, w: i32, h: i32, id: i32| unsafe {
        let wcls = to_wide(cls);
        let wtxt = to_wide(txt);
        let c = CreateWindowExW(
            ex,
            wcls.as_ptr(),
            wtxt.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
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

    mk(
        "EDIT",
        "",
        ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        12,
        12,
        304,
        24,
        PCK_EDIT_SEARCH,
    );
    mk(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
        0,
        324,
        11,
        190,
        220,
        PCK_COMBO_MOD,
    );

    let single_flag = if matches!(mode, PickerMode::MultiExclude) {
        0
    } else {
        LVS_SINGLESEL
    };
    unsafe {
        let lv = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS | single_flag | LVS_SHAREIMAGELISTS_U32,
            12,
            44,
            502,
            310,
            hwnd,
            PCK_LV_BLOCKS as usize as HMENU,
            hinst,
            std::ptr::null(),
        );
        SendMessageW(lv, WM_SETFONT, font as WPARAM, 1);
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as LPARAM,
        );
        lv_add_column(lv, 0, if ru { "Название" } else { "Name" }, 240);
        lv_add_column(lv, 1, "ID", 240);
    }

    if matches!(mode, PickerMode::ReplaceTo { .. }) {
        mk(
            "BUTTON",
            if ru { "Воздух (удалить)" } else { "Air (remove)" },
            BS_PUSHBUTTON as u32 | WS_TABSTOP,
            0,
            12,
            364,
            136,
            28,
            PCK_BTN_AIR,
        );
        mk("STATIC", "", 0, 0, 156, 370, 152, 20, PCK_LBL_INFO);
    } else {
        mk("STATIC", "", 0, 0, 12, 370, 290, 20, PCK_LBL_INFO);
    }
    mk("BUTTON", if ru { "Выбрать" } else { "Select" }, BS_DEFPUSHBUTTON as u32 | WS_TABSTOP, 0, 316, 364, 96, 28, PCK_BTN_OK);
    mk("BUTTON", if ru { "Отмена" } else { "Cancel" }, BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 418, 364, 96, 28, PCK_BTN_CANCEL);
}

fn attach_picker_catalog(hwnd: HWND, cat: &BlockCatalog) {
    let ru = PICKER_STATE
        .get()
        .and_then(|l| l.lock().ok())
        .and_then(|g| g.as_ref().map(|s| s.lang == UiLang::Ru))
        .unwrap_or(true);
    let shared = FILTER_STATE
        .get()
        .and_then(|l| l.lock().ok())
        .and_then(|g| {
            g.as_ref().and_then(|st| {
                if st.img_list != 0 {
                    Some((st.img_list, Arc::clone(&st.icon_index_by_id), st.fallback_icon_idx))
                } else {
                    None
                }
            })
        });
    unsafe {
        let (himl, owns_himl, map, fb) = match shared {
            Some((h, m, f)) => (h as HIMAGELIST, false, m, f),
            None => {
                let (h, m, f) = build_imagelist_for_catalog(cat);
                (h, true, m, f)
            }
        };
        let lv = GetDlgItem(hwnd, PCK_LV_BLOCKS);
        if !lv.is_null() {
            SendMessageW(lv, LVM_SETIMAGELIST, LVSIL_SMALL as WPARAM, himl as LPARAM);
        }
        let cb = GetDlgItem(hwnd, PCK_COMBO_MOD);
        let mut mod_ns = vec![String::new()];
        if !cb.is_null() {
            SendMessageW(cb, CB_RESETCONTENT, 0, 0);
            let all_lbl = to_wide(if ru { "Все моды" } else { "All mods" });
            SendMessageW(cb, CB_ADDSTRING, 0, all_lbl.as_ptr() as LPARAM);
            for m in &cat.mods {
                let lbl = to_wide(&format!("{} ({})", m.display_name, m.block_count));
                SendMessageW(cb, CB_ADDSTRING, 0, lbl.as_ptr() as LPARAM);
                mod_ns.push(m.namespace.clone());
            }
            SendMessageW(cb, CB_SETCURSEL, 0, 0);
        }
        if let Some(lock) = PICKER_STATE.get() {
            if let Ok(mut g) = lock.lock() {
                if let Some(st) = g.as_mut() {
                    let old_himl = if st.owns_img_list { st.img_list } else { 0 };
                    st.img_list = himl;
                    st.owns_img_list = owns_himl;
                    st.icon_index_by_id = map;
                    st.fallback_icon_idx = fb;
                    st.mod_namespaces = mod_ns;
                    if old_himl != 0 && old_himl != himl {
                        ImageList_Destroy(old_himl as HIMAGELIST);
                    }
                }
            }
        }
    }
}

fn refresh_picker_list(hwnd: HWND) {
    let query = read_edit_text(hwnd, PCK_EDIT_SEARCH);
    let mod_idx = unsafe {
        let cb = GetDlgItem(hwnd, PCK_COMBO_MOD);
        if cb.is_null() {
            0
        } else {
            SendMessageW(cb, CB_GETCURSEL, 0, 0).max(0) as usize
        }
    };
    let (lang, mode, cat_opt, ns_filter, img_map, fb_idx) =
        match PICKER_STATE.get().and_then(|l| l.lock().ok()) {
            Some(g) => match g.as_ref() {
                Some(st) => (
                    st.lang,
                    st.mode,
                    st.catalog.clone(),
                    st.mod_namespaces.get(mod_idx).cloned().unwrap_or_default(),
                    st.icon_index_by_id.clone(),
                    st.fallback_icon_idx,
                ),
                None => return,
            },
            None => return,
        };
    let include_air = matches!(mode, PickerMode::ReplaceTo { .. });
    let mut displayed = Vec::new();
    let total_matches;
    unsafe {
        let lv = GetDlgItem(hwnd, PCK_LV_BLOCKS);
        if !lv.is_null() {
            SendMessageW(lv, WM_SETREDRAW, 0, 0);
            SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
            if let Some(ref cat) = cat_opt {
                let indices = cat.search_indices(
                    &query,
                    if ns_filter.is_empty() { None } else { Some(&ns_filter) },
                    include_air,
                );
                total_matches = indices.len();
                // Cap rendered rows at 400 so typing stays instantaneous even with 5000+ modded blocks
                for (row, &idx) in indices.iter().take(400).enumerate() {
                    let b = &cat.blocks[idx];
                    let img = img_map.get(&b.id).copied().unwrap_or(fb_idx);
                    lv_insert_row(lv, row as i32, b.display_name(lang), &b.id, img);
                    displayed.push(b.id.clone());
                }
                if !displayed.is_empty() {
                    let item = LVITEMW {
                        mask: 0,
                        iItem: 0,
                        iSubItem: 0,
                        state: LVIS_SELECTED,
                        stateMask: LVIS_SELECTED,
                        pszText: std::ptr::null_mut(),
                        cchTextMax: 0,
                        iImage: 0,
                        lParam: 0,
                        iIndent: 0,
                        iGroupId: 0,
                        cColumns: 0,
                        puColumns: std::ptr::null_mut(),
                        piColFmt: std::ptr::null_mut(),
                        iGroup: 0,
                    };
                    SendMessageW(lv, LVM_SETITEMSTATE, 0, &item as *const _ as LPARAM);
                }
            } else {
                total_matches = 0;
            }
            SendMessageW(lv, WM_SETREDRAW, 1, 0);
            InvalidateRect(lv, std::ptr::null(), 1);
        } else {
            total_matches = 0;
        }
    }
    let ru = lang == UiLang::Ru;
    let info = if cat_opt.is_none() {
        if ru { "Загрузка…" } else { "Loading…" }.to_string()
    } else if total_matches > 400 {
        if ru {
            format!("Показано 400 из {}", total_matches)
        } else {
            format!("Showing 400 of {}", total_matches)
        }
    } else if ru {
        format!("Найдено: {}", total_matches)
    } else {
        format!("Found: {}", total_matches)
    };
    set_ctrl_text(hwnd, PCK_LBL_INFO, &info);
    unsafe {
        EnableWindow(GetDlgItem(hwnd, PCK_BTN_OK), i32::from(!displayed.is_empty()));
    }
    if let Some(lock) = PICKER_STATE.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(st) = g.as_mut() {
                st.displayed_block_ids = displayed;
            }
        }
    }
}

fn confirm_picker_selection(hwnd: HWND, override_ids: Option<Vec<String>>) {
    let picked = if let Some(ov) = override_ids {
        ov
    } else {
        let lv = unsafe { GetDlgItem(hwnd, PCK_LV_BLOCKS) };
        let sel = unsafe { lv_get_selected_indices(lv) };
        PICKER_STATE
            .get()
            .and_then(|l| l.lock().ok())
            .and_then(|g| {
                g.as_ref().map(|st| {
                    sel.iter()
                        .filter_map(|&i| st.displayed_block_ids.get(i).cloned())
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default()
    };
    if picked.is_empty() {
        return;
    }
    let cb = PICKER_STATE
        .get()
        .and_then(|l| l.lock().ok())
        .and_then(|mut g| g.as_mut().and_then(|st| st.on_pick.take()));
    unsafe { DestroyWindow(hwnd) };
    if let Some(f) = cb {
        f(picked);
    }
}

unsafe extern "system" fn picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = wparam as HDC;
            SetBkMode(hdc, TRANSPARENT as i32);
            return GetStockObject(WHITE_BRUSH) as LRESULT;
        }
        WM_NOTIFY => {
            if lparam != 0 {
                let hdr = &*(lparam as *const NMHDR);
                if hdr.idFrom == PCK_LV_BLOCKS as usize && hdr.code == NM_DBLCLK_U32 {
                    confirm_picker_selection(hwnd, None);
                    return 0;
                }
            }
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as i32;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == PCK_EDIT_SEARCH && code == EN_CHANGE {
                refresh_picker_list(hwnd);
                return 0;
            }
            if id == PCK_COMBO_MOD && code == CBN_SELCHANGE {
                refresh_picker_list(hwnd);
                return 0;
            }
            if id == PCK_BTN_AIR && code == BN_CLICKED {
                confirm_picker_selection(hwnd, Some(vec!["minecraft:air".to_string()]));
                return 0;
            }
            if id == PCK_BTN_OK && code == BN_CLICKED {
                confirm_picker_selection(hwnd, None);
                return 0;
            }
            if id == PCK_BTN_CANCEL && code == BN_CLICKED {
                DestroyWindow(hwnd);
                return 0;
            }
        }
        WM_KEYDOWN => {
            if wparam == VK_ESCAPE as usize {
                DestroyWindow(hwnd);
                return 0;
            }
            if wparam == VK_RETURN as usize {
                confirm_picker_selection(hwnd, None);
                return 0;
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_DESTROY => {
            if let Some(lock) = PICKER_STATE.get() {
                if let Ok(mut g) = lock.lock() {
                    if let Some(mut st) = g.take() {
                        if st.owns_img_list && st.img_list != 0 {
                            ImageList_Destroy(st.img_list as HIMAGELIST);
                            st.img_list = 0;
                        }
                        st.hwnd = 0;
                    }
                }
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
