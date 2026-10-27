//! Объявления Vulkan 1.1, которые нужны Flick: структуры, константы и функции. Свои, без
//! сторонних библиотек, — как и генератор SPIR-V. Раскладка структур — `repr(C)` в точности
//! по спецификации Vulkan (64-битные системы).
//!
//! Описатели: «главные» (`VkInstance`, `VkDevice`, `VkQueue`, `VkCommandBuffer`,
//! `VkPhysicalDevice`) — указатели, остальные — 64-битные числа.

#![allow(non_snake_case, non_camel_case_types)]

use std::ffi::{c_char, c_void};

pub type Handle = *mut c_void;
pub type NonDispatchable = u64;
pub type VkResult = i32;

pub const SUCCESS: VkResult = 0;
pub const API_VERSION_1_1: u32 = (1 << 22) | (1 << 12);
pub const WHOLE_SIZE: u64 = !0;

/// Номера видов структур (`VkStructureType`).
pub mod structure {
    pub const APPLICATION_INFO: u32 = 0;
    pub const INSTANCE_CREATE_INFO: u32 = 1;
    pub const DEVICE_QUEUE_CREATE_INFO: u32 = 2;
    pub const DEVICE_CREATE_INFO: u32 = 3;
    pub const SUBMIT_INFO: u32 = 4;
    pub const MEMORY_ALLOCATE_INFO: u32 = 5;
    pub const FENCE_CREATE_INFO: u32 = 8;
    pub const BUFFER_CREATE_INFO: u32 = 12;
    pub const IMAGE_CREATE_INFO: u32 = 14;
    pub const IMAGE_VIEW_CREATE_INFO: u32 = 15;
    pub const SHADER_MODULE_CREATE_INFO: u32 = 16;
    pub const PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
    pub const PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: u32 = 19;
    pub const PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: u32 = 20;
    pub const PIPELINE_VIEWPORT_STATE_CREATE_INFO: u32 = 22;
    pub const PIPELINE_RASTERIZATION_STATE_CREATE_INFO: u32 = 23;
    pub const PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: u32 = 24;
    pub const PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO: u32 = 25;
    pub const PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: u32 = 26;
    pub const GRAPHICS_PIPELINE_CREATE_INFO: u32 = 28;
    pub const COMPUTE_PIPELINE_CREATE_INFO: u32 = 29;
    pub const PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
    pub const SAMPLER_CREATE_INFO: u32 = 31;
    pub const DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
    pub const DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
    pub const DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
    pub const WRITE_DESCRIPTOR_SET: u32 = 35;
    pub const FRAMEBUFFER_CREATE_INFO: u32 = 37;
    pub const RENDER_PASS_CREATE_INFO: u32 = 38;
    pub const COMMAND_POOL_CREATE_INFO: u32 = 39;
    pub const COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
    pub const COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
    pub const RENDER_PASS_BEGIN_INFO: u32 = 43;
    pub const IMAGE_MEMORY_BARRIER: u32 = 45;
    pub const MEMORY_BARRIER: u32 = 46;
}

pub const QUEUE_GRAPHICS: u32 = 0x1;
pub const QUEUE_COMPUTE: u32 = 0x2;

pub const MEMORY_DEVICE_LOCAL: u32 = 0x1;
pub const MEMORY_HOST_VISIBLE: u32 = 0x2;
pub const MEMORY_HOST_COHERENT: u32 = 0x4;

pub const BUFFER_USAGE_TRANSFER_SOURCE: u32 = 0x1;
pub const BUFFER_USAGE_TRANSFER_DESTINATION: u32 = 0x2;
pub const BUFFER_USAGE_STORAGE: u32 = 0x20;
pub const BUFFER_USAGE_VERTEX: u32 = 0x80;

pub const DESCRIPTOR_COMBINED_IMAGE_SAMPLER: u32 = 1;
pub const DESCRIPTOR_STORAGE_IMAGE: u32 = 3;
pub const DESCRIPTOR_STORAGE_BUFFER: u32 = 7;

pub const STAGE_VERTEX: u32 = 0x1;
pub const STAGE_FRAGMENT: u32 = 0x10;
pub const STAGE_COMPUTE: u32 = 0x20;

pub const BIND_POINT_GRAPHICS: u32 = 0;
pub const BIND_POINT_COMPUTE: u32 = 1;

pub const COMMAND_BUFFER_PRIMARY: u32 = 0;
pub const COMMAND_BUFFER_ONE_TIME_SUBMIT: u32 = 0x1;

pub const DEVICE_TYPE_NAMES: [&str; 5] = ["other", "integrated", "discrete", "virtual", "cpu"];

#[repr(C)]
pub struct ApplicationInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pApplicationName: *const c_char,
    pub applicationVersion: u32,
    pub pEngineName: *const c_char,
    pub engineVersion: u32,
    pub apiVersion: u32,
}

#[repr(C)]
pub struct InstanceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub pApplicationInfo: *const ApplicationInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Extent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct QueueFamilyProperties {
    pub queueFlags: u32,
    pub queueCount: u32,
    pub timestampValidBits: u32,
    pub minImageTransferGranularity: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryType {
    pub propertyFlags: u32,
    pub heapIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryHeap {
    pub size: u64,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PhysicalDeviceMemoryProperties {
    pub memoryTypeCount: u32,
    pub memoryTypes: [MemoryType; 32],
    pub memoryHeapCount: u32,
    pub memoryHeaps: [MemoryHeap; 16],
}

#[repr(C)]
pub struct DeviceQueueCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queueFamilyIndex: u32,
    pub queueCount: u32,
    pub pQueuePriorities: *const f32,
}

#[repr(C)]
pub struct DeviceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queueCreateInfoCount: u32,
    pub pQueueCreateInfos: *const DeviceQueueCreateInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
    pub pEnabledFeatures: *const c_void,
}

#[repr(C)]
pub struct BufferCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub size: u64,
    pub usage: u32,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryRequirements {
    pub size: u64,
    pub alignment: u64,
    pub memoryTypeBits: u32,
}

#[repr(C)]
pub struct MemoryAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub allocationSize: u64,
    pub memoryTypeIndex: u32,
}

#[repr(C)]
pub struct ShaderModuleCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub codeSize: usize,
    pub pCode: *const u32,
}

#[repr(C)]
pub struct DescriptorSetLayoutBinding {
    pub binding: u32,
    pub descriptorType: u32,
    pub descriptorCount: u32,
    pub stageFlags: u32,
    pub pImmutableSamplers: *const NonDispatchable,
}

#[repr(C)]
pub struct DescriptorSetLayoutCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub bindingCount: u32,
    pub pBindings: *const DescriptorSetLayoutBinding,
}

#[repr(C)]
pub struct PushConstantRange {
    pub stageFlags: u32,
    pub offset: u32,
    pub size: u32,
}

#[repr(C)]
pub struct PipelineLayoutCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub setLayoutCount: u32,
    pub pSetLayouts: *const NonDispatchable,
    pub pushConstantRangeCount: u32,
    pub pPushConstantRanges: *const PushConstantRange,
}

#[repr(C)]
pub struct PipelineShaderStageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub stage: u32,
    pub module: NonDispatchable,
    pub pName: *const c_char,
    pub pSpecializationInfo: *const c_void,
}

#[repr(C)]
pub struct ComputePipelineCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub stage: PipelineShaderStageCreateInfo,
    pub layout: NonDispatchable,
    pub basePipelineHandle: NonDispatchable,
    pub basePipelineIndex: i32,
}

#[repr(C)]
pub struct DescriptorPoolSize {
    pub descriptorType: u32,
    pub descriptorCount: u32,
}

#[repr(C)]
pub struct DescriptorPoolCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub maxSets: u32,
    pub poolSizeCount: u32,
    pub pPoolSizes: *const DescriptorPoolSize,
}

#[repr(C)]
pub struct DescriptorSetAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub descriptorPool: NonDispatchable,
    pub descriptorSetCount: u32,
    pub pSetLayouts: *const NonDispatchable,
}

#[repr(C)]
pub struct DescriptorBufferInfo {
    pub buffer: NonDispatchable,
    pub offset: u64,
    pub range: u64,
}

#[repr(C)]
pub struct DescriptorImageInfo {
    pub sampler: NonDispatchable,
    pub imageView: NonDispatchable,
    pub imageLayout: u32,
}

#[repr(C)]
pub struct WriteDescriptorSet {
    pub sType: u32,
    pub pNext: *const c_void,
    pub dstSet: NonDispatchable,
    pub dstBinding: u32,
    pub dstArrayElement: u32,
    pub descriptorCount: u32,
    pub descriptorType: u32,
    pub pImageInfo: *const DescriptorImageInfo,
    pub pBufferInfo: *const DescriptorBufferInfo,
    pub pTexelBufferView: *const NonDispatchable,
}

#[repr(C)]
pub struct CommandPoolCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queueFamilyIndex: u32,
}

#[repr(C)]
pub struct CommandBufferAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub commandPool: NonDispatchable,
    pub level: u32,
    pub commandBufferCount: u32,
}

#[repr(C)]
pub struct CommandBufferBeginInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub pInheritanceInfo: *const c_void,
}

#[repr(C)]
pub struct SubmitInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const NonDispatchable,
    pub pWaitDstStageMask: *const u32,
    pub commandBufferCount: u32,
    pub pCommandBuffers: *const Handle,
    pub signalSemaphoreCount: u32,
    pub pSignalSemaphores: *const NonDispatchable,
}

#[repr(C)]
pub struct FenceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
}

/// Таблица функций Vulkan, взятых у драйвера по именам.
macro_rules! vulkan_functions {
    ($($name:ident : fn($($argument:ty),*) $(-> $result:ty)?;)*) => {
        #[allow(clippy::type_complexity)]
        pub struct Functions {
            $(pub $name: unsafe extern "system" fn($($argument),*) $(-> $result)?,)*
        }

        impl Functions {
            /// Берёт все функции у драйвера; `None` — какой-то нет.
            ///
            /// # Safety
            /// `get` должна быть настоящей `vkGetInstanceProcAddr`, `instance` — живым.
            pub unsafe fn load(get: GetInstanceProcAddr, instance: Handle) -> Result<Functions, String> {
                Ok(Functions {
                    $($name: {
                        let name = concat!("vk", stringify!($name), "\0");
                        // SAFETY: имя кончается нулём; драйвер отдаёт адрес функции с этой подписью.
                        let address = unsafe { get(instance, name.as_ptr().cast()) };
                        if address.is_null() {
                            return Err(format!("the Vulkan driver has no `vk{}`", stringify!($name)));
                        }
                        // SAFETY: подпись — из спецификации Vulkan.
                        unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn($($argument),*) $(-> $result)?>(address) }
                    },)*
                })
            }
        }
    };
}

pub type GetInstanceProcAddr = unsafe extern "system" fn(Handle, *const c_char) -> *const c_void;
pub type CreateInstance =
    unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut Handle) -> VkResult;

vulkan_functions! {
    DestroyInstance: fn(Handle, *const c_void);
    EnumeratePhysicalDevices: fn(Handle, *mut u32, *mut Handle) -> VkResult;
    GetPhysicalDeviceProperties: fn(Handle, *mut c_void);
    GetPhysicalDeviceQueueFamilyProperties: fn(Handle, *mut u32, *mut QueueFamilyProperties);
    GetPhysicalDeviceMemoryProperties: fn(Handle, *mut PhysicalDeviceMemoryProperties);
    CreateDevice: fn(Handle, *const DeviceCreateInfo, *const c_void, *mut Handle) -> VkResult;
    DestroyDevice: fn(Handle, *const c_void);
    GetDeviceQueue: fn(Handle, u32, u32, *mut Handle);
    DeviceWaitIdle: fn(Handle) -> VkResult;
    CreateBuffer: fn(Handle, *const BufferCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyBuffer: fn(Handle, NonDispatchable, *const c_void);
    GetBufferMemoryRequirements: fn(Handle, NonDispatchable, *mut MemoryRequirements);
    AllocateMemory: fn(Handle, *const MemoryAllocateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    FreeMemory: fn(Handle, NonDispatchable, *const c_void);
    BindBufferMemory: fn(Handle, NonDispatchable, NonDispatchable, u64) -> VkResult;
    MapMemory: fn(Handle, NonDispatchable, u64, u64, u32, *mut *mut c_void) -> VkResult;
    UnmapMemory: fn(Handle, NonDispatchable);
    CreateShaderModule: fn(Handle, *const ShaderModuleCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyShaderModule: fn(Handle, NonDispatchable, *const c_void);
    CreateDescriptorSetLayout: fn(Handle, *const DescriptorSetLayoutCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyDescriptorSetLayout: fn(Handle, NonDispatchable, *const c_void);
    CreatePipelineLayout: fn(Handle, *const PipelineLayoutCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyPipelineLayout: fn(Handle, NonDispatchable, *const c_void);
    CreateComputePipelines: fn(Handle, NonDispatchable, u32, *const ComputePipelineCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyPipeline: fn(Handle, NonDispatchable, *const c_void);
    CreateDescriptorPool: fn(Handle, *const DescriptorPoolCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyDescriptorPool: fn(Handle, NonDispatchable, *const c_void);
    AllocateDescriptorSets: fn(Handle, *const DescriptorSetAllocateInfo, *mut NonDispatchable) -> VkResult;
    UpdateDescriptorSets: fn(Handle, u32, *const WriteDescriptorSet, u32, *const c_void);
    CreateCommandPool: fn(Handle, *const CommandPoolCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyCommandPool: fn(Handle, NonDispatchable, *const c_void);
    AllocateCommandBuffers: fn(Handle, *const CommandBufferAllocateInfo, *mut Handle) -> VkResult;
    BeginCommandBuffer: fn(Handle, *const CommandBufferBeginInfo) -> VkResult;
    EndCommandBuffer: fn(Handle) -> VkResult;
    CmdBindPipeline: fn(Handle, u32, NonDispatchable);
    CmdBindDescriptorSets: fn(Handle, u32, NonDispatchable, u32, u32, *const NonDispatchable, u32, *const u32);
    CmdPushConstants: fn(Handle, NonDispatchable, u32, u32, u32, *const c_void);
    CmdDispatch: fn(Handle, u32, u32, u32);
    CreateFence: fn(Handle, *const FenceCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyFence: fn(Handle, NonDispatchable, *const c_void);
    WaitForFences: fn(Handle, u32, *const NonDispatchable, u32, u64) -> VkResult;
    QueueSubmit: fn(Handle, u32, *const SubmitInfo, NonDispatchable) -> VkResult;
}
