use anyhow::{Context, Result, anyhow, bail};
use ash::vk::{self, Handle};
use openxr as xr;
use std::ffi::{CStr, CString};
use wgpu::{self as w, hal::{self, vulkan as v}};

pub(super) fn load() -> Result<xr::Entry, xr::EntryError> {
    // Only the platform's OpenXR loader name is looked up in the dynamic loader's search path.
    unsafe { xr::Entry::load(&()) }
}

type Session = xr::Session<xr::Vulkan>;

pub(crate) struct PassthroughComposition<'a> {
    raw: xr::sys::CompositionLayerPassthroughFB,
    layer: std::marker::PhantomData<&'a xr::PassthroughLayerFB>,
}

impl<'a> PassthroughComposition<'a> {
    pub(crate) fn new(layer: &'a xr::PassthroughLayerFB) -> Self {
        use xr::sys::Handle;
        Self { raw: xr::sys::CompositionLayerPassthroughFB {
            ty: xr::sys::CompositionLayerPassthroughFB::TYPE,
            next: std::ptr::null(),
            flags: xr::CompositionLayerFlags::EMPTY,
            space: xr::sys::Space::NULL,
            layer_handle: layer.as_raw(),
        }, layer: std::marker::PhantomData }
    }

    pub(crate) fn header(&self) -> &xr::CompositionLayerBase<'a, xr::Vulkan> {
        // OpenXR layers start with the base header. The wrapper keeps the
        // passthrough layer borrowed until frame submission finishes.
        unsafe { &*std::ptr::from_ref(&self.raw).cast() }
    }
}

pub(crate) type ControllerKey = xr::sys::ControllerModelKeyMSFT;

fn model_result(result: xr::sys::Result) -> xr::Result<()> {
    if result.into_raw() < 0 { Err(result) } else { Ok(()) }
}

pub(crate) fn controller_key(session: &Session, path: xr::Path) -> xr::Result<Option<ControllerKey>> {
    let Some(ext) = &session.instance().exts().msft_controller_model else { return Ok(None); };
    let mut state = xr::sys::ControllerModelKeyStateMSFT::out(std::ptr::null_mut());
    model_result(unsafe { (ext.get_controller_model_key)(session.as_raw(), path, state.as_mut_ptr()) })?;
    let key = unsafe { state.assume_init() }.model_key;
    Ok((key != ControllerKey::NULL).then_some(key))
}

pub(crate) fn controller_data(session: &Session, key: ControllerKey) -> xr::Result<(Vec<u8>, Vec<(String, String)>)> {
    use xr::sys as sys;
    let ext = session.instance().exts().msft_controller_model.as_ref().ok_or(sys::Result::ERROR_FUNCTION_UNSUPPORTED)?;
    let mut count = 0;
    let mut bytes = Vec::<u8>::new();
    unsafe {
        model_result((ext.load_controller_model)(session.as_raw(), key, 0, &mut count, std::ptr::null_mut()))?;
        bytes.try_reserve_exact(count as usize).map_err(|_|sys::Result::ERROR_OUT_OF_MEMORY)?;
        model_result((ext.load_controller_model)(session.as_raw(), key, count, &mut count, bytes.as_mut_ptr()))?;
        bytes.set_len(count as usize);
    }
    let mut props = sys::ControllerModelPropertiesMSFT { ty: sys::ControllerModelPropertiesMSFT::TYPE,
        next: std::ptr::null_mut(), node_capacity_input: 0, node_count_output: 0, node_properties: std::ptr::null_mut() };
    model_result(unsafe { (ext.get_controller_model_properties)(session.as_raw(), key, &mut props) })?;
    let prop = sys::ControllerModelNodePropertiesMSFT { ty: sys::ControllerModelNodePropertiesMSFT::TYPE,
        next: std::ptr::null_mut(), node_name: [0; sys::MAX_CONTROLLER_MODEL_NODE_NAME_SIZE_MSFT],
        parent_node_name: [0; sys::MAX_CONTROLLER_MODEL_NODE_NAME_SIZE_MSFT] };
    let mut names = vec![prop; props.node_count_output as usize];
    props.node_capacity_input = props.node_count_output;
    props.node_properties = names.as_mut_ptr();
    model_result(unsafe { (ext.get_controller_model_properties)(session.as_raw(), key, &mut props) })?;
    names.truncate(props.node_count_output as usize);
    let text = |name: &[_]| CStr::from_bytes_until_nul(bytemuck::cast_slice(name)).unwrap_or(c"").to_string_lossy().into_owned();
    Ok((bytes, names.into_iter().map(|n| (text(&n.parent_node_name), text(&n.node_name))).collect()))
}

pub(crate) struct ControllerJoints(Vec<xr::sys::ControllerModelNodeStateMSFT>);

impl ControllerJoints {
    pub(crate) fn new(count: usize) -> Self {
        use xr::sys as sys;
        Self(vec![sys::ControllerModelNodeStateMSFT { ty: sys::ControllerModelNodeStateMSFT::TYPE,
            next: std::ptr::null_mut(), node_pose: xr::Posef::IDENTITY }; count])
    }

    pub(crate) fn locate(&mut self, session: &Session, key: ControllerKey) -> xr::Result<impl Iterator<Item = xr::Posef> + '_> {
        use xr::sys as sys;
        let ext = session.instance().exts().msft_controller_model.as_ref().ok_or(sys::Result::ERROR_FUNCTION_UNSUPPORTED)?;
        let mut state = sys::ControllerModelStateMSFT { ty: sys::ControllerModelStateMSFT::TYPE, next: std::ptr::null_mut(),
            node_capacity_input: self.0.len() as u32, node_count_output: 0, node_states: self.0.as_mut_ptr() };
        model_result(unsafe { (ext.get_controller_model_state)(session.as_raw(), key, &mut state) })?;
        Ok(self.0.iter().take(state.node_count_output as usize).map(|node| node.node_pose))
    }
}

pub(super) struct Gpu {
    pub device: w::Device,
    pub queue: w::Queue,
}

fn extra_extensions(extensions: &[&CStr], required: &str) -> Result<Vec<CString>> {
    required.split_ascii_whitespace()
        .filter(|name| !extensions.iter().any(|ext| ext.to_bytes() == name.as_bytes()))
        .map(|name| CString::new(name).map_err(Into::into)).collect()
}

impl Gpu {
    pub fn open(xr_instance: &xr::Instance, system: xr::SystemId) -> Result<Self> {
        let modern = xr_instance.exts().khr_vulkan_enable2.is_some();
        let requirements = xr_instance.graphics_requirements::<xr::Vulkan>(system)?;
        // Load from the platform Vulkan loader, not from a third-party driver DLL.
        let entry = unsafe { ash::Entry::load()? };
        let available = unsafe { entry.try_enumerate_instance_version()? }.unwrap_or(vk::API_VERSION_1_0);
        let min = requirements.min_api_version_supported;
        let version = available.min(vk::API_VERSION_1_3);
        if version < vk::make_api_version(0, min.major() as u32, min.minor() as u32, 0) {
            bail!("Available graphics context version does not meet the OpenXR Vulkan requirements");
        }
        let flags = w::InstanceFlags::empty();
        let extensions = v::Instance::desired_extensions(&entry, version, flags).map_err(|e| anyhow!("{e:?}"))?;
        let extra = if modern { Vec::new() } else { extra_extensions(&extensions, &xr_instance.vulkan_legacy_instance_extensions(system)?)? };
        let names: Vec<_> = extensions.iter().copied().chain(extra.iter().map(CString::as_c_str)).map(CStr::as_ptr).collect();
        let app = vk::ApplicationInfo::default().application_name(c"Baku").engine_name(c"Baku").api_version(version);
        let create_info = vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&names);
        // Ash and OpenXR use ABI-identical Vulkan handles and vkGetInstanceProcAddr.
        let create_proc = unsafe { std::mem::transmute(entry.static_fn().get_instance_proc_addr) };
        let raw = if modern {
            let raw = unsafe { xr_instance.create_vulkan_instance(system, create_proc, (&create_info as *const vk::InstanceCreateInfo<'_>).cast())? }
                .map_err(|result| vk::Result::from_raw(result))?;
            unsafe { ash::Instance::load(entry.static_fn(), vk::Instance::from_raw(raw as u64)) }
        } else {
            unsafe { entry.create_instance(&create_info, None)? }
        };
        let physical = unsafe { xr_instance.vulkan_graphics_device(system, raw.handle().as_raw() as _) };
        // The HAL owns the VkInstance after wrapping it, including on all later error paths.
        let instance = unsafe { v::Instance::from_raw(entry, raw, version, 0, None, extensions,
            flags, Default::default(), false, None) }.map_err(|e| anyhow!("{e:?}"))?;
        let physical = vk::PhysicalDevice::from_raw(physical? as u64);
        let instance = unsafe { w::Instance::from_hal::<hal::api::Vulkan>(instance) };
        let adapter = pollster::block_on(instance.enumerate_adapters(w::Backends::VULKAN)).into_iter()
            .find(|adapter| unsafe { adapter.as_hal::<hal::api::Vulkan>() }
                .is_some_and(|hal| hal.raw_physical_device() == physical))
            .context("The OpenXR Vulkan physical device is not supported by the viewport renderer")?;
        let desc = w::DeviceDescriptor { label: Some("OpenXR viewport"), ..Default::default() };
        let opened = {
            let adapter = unsafe { adapter.as_hal::<hal::api::Vulkan>() }.context("Missing Vulkan adapter")?;
            let instance = adapter.shared_instance().raw_instance();
            let family = unsafe { instance.get_physical_device_queue_family_properties(physical) }.iter()
                .position(|props| props.queue_count > 0 && props.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .context("OpenXR Vulkan device has no graphics queue")? as u32;
            let extensions = adapter.required_device_extensions(desc.required_features);
            let extra = if modern { Vec::new() } else { extra_extensions(&extensions, &xr_instance.vulkan_legacy_device_extensions(system)?)? };
            let mut features = adapter.physical_device_features(&extensions, desc.required_features);
            let queue = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&[1.])];
            let names: Vec<_> = extensions.iter().copied().chain(extra.iter().map(CString::as_c_str)).map(CStr::as_ptr).collect();
            let info = features.add_to_device_create(vk::DeviceCreateInfo::default().queue_create_infos(&queue).enabled_extension_names(&names));
            let raw = if modern {
                let raw = unsafe { xr_instance.create_vulkan_device(system, create_proc, physical.as_raw() as _, (&info as *const vk::DeviceCreateInfo<'_>).cast())? }
                    .map_err(|result| vk::Result::from_raw(result))?;
                unsafe { ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(raw as u64)) }
            } else { unsafe { instance.create_device(physical, &info, None)? } };
            // Match the queue and supported features of the device actually created above.
            unsafe { adapter.device_from_raw(raw, None, &extensions, desc.required_features,
                &desc.required_limits, &desc.memory_hints, family, 0) }.map_err(|e| anyhow!("{e:?}"))?
        };
        let (device, queue) = unsafe { adapter.create_device_from_hal::<hal::api::Vulkan>(opened, &desc)? };
        Ok(Self { device, queue })
    }

    pub fn create_session(&self, instance: &xr::Instance, system: xr::SystemId)
        -> Result<(xr::Session<xr::Vulkan>, xr::FrameWaiter, xr::FrameStream<xr::Vulkan>)>
    {
        let binding = self.binding()?;
        // The viewport worker retains this Gpu until after its frame stream, swapchains and session.
        Ok(unsafe { instance.create_session::<xr::Vulkan>(system, &binding)? })
    }

    fn binding(&self) -> Result<xr::vulkan::SessionCreateInfo> {
        let hal = unsafe { self.device.as_hal::<hal::api::Vulkan>() }.context("Missing XR Vulkan device")?;
        Ok(xr::vulkan::SessionCreateInfo {
            instance: hal.shared_instance().raw_instance().handle().as_raw() as _,
            physical_device: hal.raw_physical_device().as_raw() as _,
            device: hal.raw_device().handle().as_raw() as _,
            queue_family_index: hal.queue_family_index(), queue_index: hal.queue_index(),
        })
    }
}

pub(super) fn format(session: &xr::Session<xr::Vulkan>) -> Result<(u32, w::TextureFormat)> {
    let formats = session.enumerate_swapchain_formats()?;
    [
        (vk::Format::R8G8B8A8_SRGB, w::TextureFormat::Rgba8UnormSrgb),
        (vk::Format::B8G8R8A8_SRGB, w::TextureFormat::Bgra8UnormSrgb),
        (vk::Format::R8G8B8A8_UNORM, w::TextureFormat::Rgba8Unorm),
        (vk::Format::B8G8R8A8_UNORM, w::TextureFormat::Bgra8Unorm),
        (vk::Format::R16G16B16A16_SFLOAT, w::TextureFormat::Rgba16Float),
    ].into_iter().find_map(|(format, wgpu)| {
        let raw = format.as_raw() as u32;
        formats.contains(&raw).then_some((raw, wgpu))
    }).context("The OpenXR runtime did not provide an RGBA color swapchain format")
}

pub(super) struct Eye {
    pub views: Vec<w::TextureView>,
    pub depth: w::TextureView,
    pub chain: xr::Swapchain<xr::Vulkan>,
    pub rect: xr::Rect2Di,
}

impl Eye {
    pub fn new(gpu: &Gpu, session: &xr::Session<xr::Vulkan>, view: xr::ViewConfigurationView,
        (format, texture_format): (u32, w::TextureFormat)) -> Result<Self> {
        let width = view.recommended_image_rect_width;
        let height = view.recommended_image_rect_height;
        let chain = session.create_swapchain(&xr::SwapchainCreateInfo {
            create_flags: xr::SwapchainCreateFlags::EMPTY,
            usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
            format, sample_count: 1, width, height, face_count: 1, array_size: 1, mip_count: 1,
        })?;
        let extent = w::Extent3d { width, height, depth_or_array_layers: 1 };
        let desc = w::TextureDescriptor {
            label: Some("OpenXR eye"), size: extent, mip_level_count: 1, sample_count: 1,
            dimension: w::TextureDimension::D2, format: texture_format, usage: w::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
        };
        let hal_desc = hal::TextureDescriptor {
            label: desc.label, size: extent, mip_level_count: 1, sample_count: 1,
            dimension: desc.dimension, format: desc.format, usage: w::TextureUses::COLOR_TARGET,
            memory_flags: hal::MemoryFlags::empty(), view_formats: Vec::new(),
        };
        let views = chain.enumerate_images()?.into_iter().map(|raw| {
            // OpenXR owns the VkImage. Release the view before dropping the swapchain,
            // and do not invoke vkDestroyImage when wgpu finishes with it.
            let texture = unsafe {
                let device = gpu.device.as_hal::<hal::api::Vulkan>().unwrap();
                device.texture_from_raw(vk::Image::from_raw(raw), &hal_desc, Some(Box::new(|| {})), v::TextureMemory::External)
            };
            unsafe { gpu.device.create_texture_from_hal::<hal::api::Vulkan>(texture, &desc, w::TextureUses::UNINITIALIZED) }
                .create_view(&Default::default())
        }).collect();
        let depth = gpu.device.create_texture(&w::TextureDescriptor {
            label: Some("OpenXR depth"), format: w::TextureFormat::Depth32Float,
            ..desc
        }).create_view(&Default::default());
        let rect = xr::Rect2Di { offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di { width: width.try_into()?, height: height.try_into()? } };
        Ok(Self { views, depth, chain, rect })
    }
}
