//! What the window is drawn with: DirectX 12 and as little memory as it can do with. It
//! runs next to games, and each small window is a process of its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
use eframe::wgpu;

/// DirectX 12 found no graphics card and draws with the processor.
static SOFTWARE: AtomicBool = AtomicBool::new(false);

/// `any`: also Vulkan and OpenGL, for a card too old for DirectX 12.
pub fn setup(glass: bool, any: bool) -> WgpuConfiguration {
    let mut gpu = WgpuConfiguration::default();
    let WgpuSetup::CreateNew(s) = &mut gpu.wgpu_setup else {
        return gpu;
    };
    if !any {
        s.instance_descriptor.backends = wgpu::Backends::DX12;
    }
    if glass {
        // The one way to a see-through window that every Windows 11 driver has.
        s.instance_descriptor
            .backend_options
            .dx12
            .presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    let usual = Arc::clone(&s.device_descriptor);
    s.device_descriptor = Arc::new(move |adapter| {
        let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        SOFTWARE.store(software, Ordering::Relaxed);
        wgpu::DeviceDescriptor {
            // The usual hint sets aside blocks of 128 MB, made for games.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..usual(adapter)
        }
    });
    gpu
}

pub fn only_software() -> bool {
    SOFTWARE.load(Ordering::Relaxed)
}
