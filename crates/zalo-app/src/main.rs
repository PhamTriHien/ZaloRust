#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;
use zalo_app::app::ZaloApp;
use zalo_app::platform::{WINDOW_GEOMETRY_KV_KEY, WindowGeometry};

fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if let Ok(logs_dir) = zalo_store::paths::logs_dir() {
        let log_path = logs_dir.join("zalo-rust.log");
        zalo_app::platform::rotate_log_if_oversized(&log_path, 10 * 1024 * 1024);
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(Mutex::new(file))
                .try_init();
            return;
        }
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init();
}

fn load_window_icon() -> Option<eframe::egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../assets/zalo_rust.ico")).ok()?;
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(eframe::egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

fn load_saved_window_geometry() -> WindowGeometry {
    let Ok(db_path) = zalo_store::AccountStore::default_store()
        .and_then(|s| s.resolve_active_db_path())
        .or_else(|_| zalo_store::paths::db_path())
    else {
        return WindowGeometry::default();
    };
    if !db_path.exists() {
        return WindowGeometry::default();
    }
    let Ok(db) = zalo_store::ZaloDb::open(db_path) else {
        return WindowGeometry::default();
    };
    db.get_kv(WINDOW_GEOMETRY_KV_KEY)
        .ok()
        .flatten()
        .as_deref()
        .and_then(WindowGeometry::parse_json)
        .unwrap_or_default()
}

fn main() -> eframe::Result {
    if std::env::args_os().any(|arg| arg == "--unregister-uri") {
        let _ = zalo_app::platform::set_zalo_uri_protocol_registered(false);
        return Ok(());
    }

    let Some(_single_instance) = zalo_app::platform::acquire_single_instance() else {
        return Ok(());
    };

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let _ = std::env::set_current_dir(dir);
    }
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    init_logging();
    zalo_app::platform::init_tray_icon();
    zalo_app::platform::ensure_start_menu_aumid_shortcut();
    zalo_app::platform::init_toast_com_activator();

    let geom = load_saved_window_geometry().sanitized_for_monitors();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([geom.width, geom.height])
        .with_min_inner_size([820.0, 560.0])
        .with_transparent(true)
        .with_title("Zalo");
    if let (Some(x), Some(y)) = (geom.x, geom.y) {
        viewport = viewport.with_position([x, y]);
    }
    if geom.maximized {
        viewport = viewport.with_maximized(true);
    }
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let mut wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    #[cfg(windows)]
    {
        wgpu_setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        wgpu_setup
            .instance_descriptor
            .backend_options
            .dx12
            .presentation_system = eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    #[cfg(target_os = "macos")]
    {
        wgpu_setup.instance_descriptor.backends = eframe::wgpu::Backends::METAL;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        wgpu_setup.instance_descriptor.backends =
            eframe::wgpu::Backends::VULKAN | eframe::wgpu::Backends::GL;
    }
    wgpu_setup.power_preference = eframe::wgpu::PowerPreference::LowPower;
    wgpu_setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
        let device_rank = |device_type: eframe::wgpu::DeviceType| match device_type {
            eframe::wgpu::DeviceType::IntegratedGpu => 0,
            eframe::wgpu::DeviceType::DiscreteGpu => 1,
            eframe::wgpu::DeviceType::VirtualGpu => 2,
            eframe::wgpu::DeviceType::Other => 3,
            eframe::wgpu::DeviceType::Cpu => 4,
        };
        #[cfg(windows)]
        let preferred_backend = eframe::wgpu::Backend::Dx12;
        #[cfg(target_os = "macos")]
        let preferred_backend = eframe::wgpu::Backend::Metal;
        #[cfg(not(any(windows, target_os = "macos")))]
        let preferred_backend = eframe::wgpu::Backend::Vulkan;

        let selected = if let Some(hw) = adapters
            .iter()
            .filter(|adapter| {
                let info = adapter.get_info();
                info.backend == preferred_backend
                    && matches!(
                        info.device_type,
                        eframe::wgpu::DeviceType::IntegratedGpu
                            | eframe::wgpu::DeviceType::DiscreteGpu
                    )
                    && surface.is_some_and(|s| adapter.is_surface_supported(s))
            })
            .min_by_key(|adapter| device_rank(adapter.get_info().device_type))
        {
            hw.clone()
        } else {
            adapters
                .iter()
                .filter(|adapter| surface.is_none_or(|s| adapter.is_surface_supported(s)))
                .min_by_key(|adapter| {
                    let info = adapter.get_info();
                    let backend_rank = u8::from(info.backend != preferred_backend);
                    (backend_rank, device_rank(info.device_type))
                })
                .cloned()
                .ok_or_else(|| "No compatible wgpu adapter found".to_owned())?
        };
        let info = selected.get_info();
        tracing::info!(
            backend = ?info.backend,
            device_type = ?info.device_type,
            name = %info.name,
            "Selected wgpu adapter"
        );
        Ok(selected)
    }));
    wgpu_setup.device_descriptor = Arc::new(|adapter| {
        let base_limits = if adapter.get_info().backend == eframe::wgpu::Backend::Gl {
            eframe::wgpu::Limits::downlevel_webgl2_defaults()
        } else {
            eframe::wgpu::Limits::default()
        };

        eframe::wgpu::DeviceDescriptor {
            label: Some("egui wgpu device"),
            required_limits: eframe::wgpu::Limits {
                max_texture_dimension_2d: 8192,
                ..base_limits
            },
            memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }
    });

    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default()
        .with_surface_config(eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY);
    wgpu_options.wgpu_setup = eframe::egui_wgpu::WgpuSetup::CreateNew(wgpu_setup);

    let options = eframe::NativeOptions {
        viewport,
        clipboard_shortcuts: false,
        wgpu_options,
        ..Default::default()
    };

    let result = eframe::run_native(
        "Zalo",
        options,
        Box::new(|cc| Ok(Box::new(ZaloApp::new(cc)?))),
    );
    zalo_app::platform::cleanup_tray_icon();
    result
}
