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
pub const INCOMPLETE: VkResult = 5;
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
pub const MEMORY_HOST_CACHED: u32 = 0x8;

pub const BUFFER_USAGE_TRANSFER_SOURCE: u32 = 0x1;
pub const BUFFER_USAGE_TRANSFER_DESTINATION: u32 = 0x2;
pub const BUFFER_USAGE_STORAGE: u32 = 0x20;
pub const BUFFER_USAGE_VERTEX: u32 = 0x80;
pub const BUFFER_USAGE_INDEX: u32 = 0x40;
pub const INDEX_TYPE_UINT32: u32 = 1;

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

pub const FORMAT_R32_UINT: u32 = 98;
pub const FORMAT_R32_SINT: u32 = 99;
pub const FORMAT_R32_FLOAT: u32 = 100;
pub const FORMAT_R32G32_FLOAT: u32 = 103;
pub const FORMAT_R32G32B32_FLOAT: u32 = 106;
pub const FORMAT_R32G32B32A32_FLOAT: u32 = 109;
pub const FORMAT_R8G8B8A8_UNORM: u32 = 37;
pub const FORMAT_R8G8B8A8_SRGB: u32 = 43;
pub const FORMAT_R32G32B32A32_SFLOAT: u32 = 109;
pub const FORMAT_D32_FLOAT: u32 = 126;

pub const IMAGE_USAGE_TRANSFER_SOURCE: u32 = 0x1;
pub const IMAGE_USAGE_TRANSFER_DESTINATION: u32 = 0x2;
pub const IMAGE_USAGE_SAMPLED: u32 = 0x4;
pub const IMAGE_USAGE_STORAGE: u32 = 0x8;
pub const IMAGE_USAGE_COLOR_ATTACHMENT: u32 = 0x10;
pub const IMAGE_USAGE_DEPTH_ATTACHMENT: u32 = 0x20;

pub const ASPECT_COLOR: u32 = 0x1;
pub const ASPECT_DEPTH: u32 = 0x2;

pub const LAYOUT_UNDEFINED: u32 = 0;
pub const LAYOUT_GENERAL: u32 = 1;
pub const LAYOUT_COLOR_ATTACHMENT: u32 = 2;
pub const LAYOUT_SHADER_READ_ONLY: u32 = 5;
pub const LAYOUT_DEPTH_ATTACHMENT: u32 = 3;
pub const LAYOUT_TRANSFER_SOURCE: u32 = 6;
pub const LAYOUT_TRANSFER_DESTINATION: u32 = 7;

/// Стадии конвейера (для барьеров; не путать со стадиями шейдеров `STAGE_*`).
pub const PIPELINE_STAGE_TOP_OF_PIPE: u32 = 0x1;
pub const PIPELINE_STAGE_VERTEX_SHADER: u32 = 0x8;
pub const PIPELINE_STAGE_FRAGMENT_SHADER: u32 = 0x80;
pub const PIPELINE_STAGE_EARLY_FRAGMENT_TESTS: u32 = 0x100;
pub const PIPELINE_STAGE_LATE_FRAGMENT_TESTS: u32 = 0x200;
pub const PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT: u32 = 0x400;
pub const PIPELINE_STAGE_COMPUTE_SHADER: u32 = 0x800;
pub const PIPELINE_STAGE_TRANSFER: u32 = 0x1000;
pub const PIPELINE_STAGE_HOST: u32 = 0x4000;
pub const PIPELINE_STAGE_ALL_COMMANDS: u32 = 0x10000;

pub const ACCESS_SHADER_READ: u32 = 0x20;
pub const ACCESS_SHADER_WRITE: u32 = 0x40;
pub const ACCESS_COLOR_READ: u32 = 0x80;
pub const ACCESS_COLOR_WRITE: u32 = 0x100;
pub const ACCESS_DEPTH_READ: u32 = 0x200;
pub const ACCESS_DEPTH_WRITE: u32 = 0x400;
pub const ACCESS_TRANSFER_READ: u32 = 0x800;
pub const ACCESS_TRANSFER_WRITE: u32 = 0x1000;
pub const ACCESS_HOST_READ: u32 = 0x2000;
pub const ACCESS_HOST_WRITE: u32 = 0x4000;
pub const ACCESS_MEMORY_READ: u32 = 0x8000;
pub const ACCESS_MEMORY_WRITE: u32 = 0x10000;
/// Картинку можно видеть в другом формате того же размера точки (sRGB ↔ UNORM).
pub const IMAGE_CREATE_MUTABLE_FORMAT: u32 = 0x8;
/// Назначения картинки — по любому из её форматов (хранение — у вида UNORM картинки sRGB).
pub const IMAGE_CREATE_EXTENDED_USAGE: u32 = 0x100;
/// `VkImageViewUsageCreateInfo` (Vulkan 1.1): назначения одного вида картинки.
pub const STRUCTURE_IMAGE_VIEW_USAGE_CREATE_INFO: u32 = 1_000_117_002;

#[repr(C)]
pub struct ImageViewUsageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClearDepthStencilValue {
    pub depth: f32,
    pub stencil: u32,
}

pub const SUBPASS_EXTERNAL: u32 = !0;
pub const QUEUE_FAMILY_IGNORED: u32 = !0;
pub const ATTACHMENT_LOAD: u32 = 0;
pub const ATTACHMENT_LOAD_DONT_CARE: u32 = 2;
pub const ATTACHMENT_STORE: u32 = 0;
pub const ATTACHMENT_STORE_DONT_CARE: u32 = 1;
pub const SAMPLE_COUNT_1: u32 = 1;
pub const IMAGE_TYPE_2D: u32 = 1;
pub const IMAGE_VIEW_TYPE_2D: u32 = 1;
pub const IMAGE_TILING_OPTIMAL: u32 = 0;
pub const COLOR_WRITE_ALL: u32 = 0xF;
pub const BLEND_OPERATION_ADD: u32 = 0;
pub const VERTEX_INPUT_RATE_VERTEX: u32 = 0;
pub const VERTEX_INPUT_RATE_INSTANCE: u32 = 1;
pub const POLYGON_MODE_FILL: u32 = 0;
pub const FILTER_NEAREST: u32 = 0;
pub const FILTER_LINEAR: u32 = 1;
pub const MIPMAP_NEAREST: u32 = 0;
pub const MIPMAP_LINEAR: u32 = 1;
/// Без верхней границы уровня у сэмплера (`VK_LOD_CLAMP_NONE`).
pub const LOD_CLAMP_NONE: f32 = 1000.0;
pub const ADDRESS_REPEAT: u32 = 0;
pub const ADDRESS_CLAMP_TO_EDGE: u32 = 2;

/// Номера полей `VkPhysicalDeviceFeatures` (55 чисел `VkBool32`).
pub const FEATURE_COUNT: usize = 55;

/// `VkPhysicalDeviceProperties2` и `VkPhysicalDeviceFloatControlsProperties` (Vulkan 1.2,
/// `VK_KHR_shader_float_controls`): `sType` и номер поля
/// `shaderSignedZeroInfNanPreserveFloat32` в числах `u32` структуры.
pub const PHYSICAL_DEVICE_PROPERTIES_2: u32 = 1_000_059_001;
pub const PHYSICAL_DEVICE_FLOAT_CONTROLS_PROPERTIES: u32 = 1_000_197_000;
pub const SIGNED_ZERO_INF_NAN_PRESERVE_FLOAT32_WORD: usize = 7;
/// Размер `VkExtensionProperties`: имя (256 байтов) и версия.
pub const EXTENSION_PROPERTIES_SIZE: usize = 260;
pub const FEATURE_VERTEX_PIPELINE_STORES_AND_ATOMICS: usize = 25;
pub const FEATURE_FRAGMENT_STORES_AND_ATOMICS: usize = 26;

pub const BLEND_ZERO: u32 = 0;
pub const BLEND_ONE: u32 = 1;
pub const BLEND_SOURCE_ALPHA: u32 = 6;
pub const BLEND_ONE_MINUS_SOURCE_ALPHA: u32 = 7;

pub const COMPARE_LESS: u32 = 1;
pub const COMPARE_ALWAYS: u32 = 7;
pub const CULL_NONE: u32 = 0;
pub const CULL_BACK: u32 = 2;
pub const FRONT_COUNTER_CLOCKWISE: u32 = 0;
pub const TOPOLOGY_TRIANGLE_LIST: u32 = 3;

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

#[repr(C)]
pub struct ImageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub imageType: u32,
    pub format: u32,
    pub extent: Extent3D,
    pub mipLevels: u32,
    pub arrayLayers: u32,
    pub samples: u32,
    pub tiling: u32,
    pub usage: u32,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub initialLayout: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ImageSubresourceRange {
    pub aspectMask: u32,
    pub baseMipLevel: u32,
    pub levelCount: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
pub struct ImageViewCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub image: NonDispatchable,
    pub viewType: u32,
    pub format: u32,
    pub components: [u32; 4],
    pub subresourceRange: ImageSubresourceRange,
}

#[repr(C)]
pub struct AttachmentDescription {
    pub flags: u32,
    pub format: u32,
    pub samples: u32,
    pub loadOp: u32,
    pub storeOp: u32,
    pub stencilLoadOp: u32,
    pub stencilStoreOp: u32,
    pub initialLayout: u32,
    pub finalLayout: u32,
}

#[repr(C)]
pub struct AttachmentReference {
    pub attachment: u32,
    pub layout: u32,
}

#[repr(C)]
pub struct SubpassDescription {
    pub flags: u32,
    pub pipelineBindPoint: u32,
    pub inputAttachmentCount: u32,
    pub pInputAttachments: *const AttachmentReference,
    pub colorAttachmentCount: u32,
    pub pColorAttachments: *const AttachmentReference,
    pub pResolveAttachments: *const AttachmentReference,
    pub pDepthStencilAttachment: *const AttachmentReference,
    pub preserveAttachmentCount: u32,
    pub pPreserveAttachments: *const u32,
}

#[repr(C)]
pub struct SubpassDependency {
    pub srcSubpass: u32,
    pub dstSubpass: u32,
    pub srcStageMask: u32,
    pub dstStageMask: u32,
    pub srcAccessMask: u32,
    pub dstAccessMask: u32,
    pub dependencyFlags: u32,
}

#[repr(C)]
pub struct RenderPassCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub attachmentCount: u32,
    pub pAttachments: *const AttachmentDescription,
    pub subpassCount: u32,
    pub pSubpasses: *const SubpassDescription,
    pub dependencyCount: u32,
    pub pDependencies: *const SubpassDependency,
}

#[repr(C)]
pub struct FramebufferCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub renderPass: NonDispatchable,
    pub attachmentCount: u32,
    pub pAttachments: *const NonDispatchable,
    pub width: u32,
    pub height: u32,
    pub layers: u32,
}

#[repr(C)]
pub struct VertexInputBindingDescription {
    pub binding: u32,
    pub stride: u32,
    pub inputRate: u32,
}

#[repr(C)]
pub struct VertexInputAttributeDescription {
    pub location: u32,
    pub binding: u32,
    pub format: u32,
    pub offset: u32,
}

#[repr(C)]
pub struct PipelineVertexInputStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub vertexBindingDescriptionCount: u32,
    pub pVertexBindingDescriptions: *const VertexInputBindingDescription,
    pub vertexAttributeDescriptionCount: u32,
    pub pVertexAttributeDescriptions: *const VertexInputAttributeDescription,
}

#[repr(C)]
pub struct PipelineInputAssemblyStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub topology: u32,
    pub primitiveRestartEnable: u32,
}

#[repr(C)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub minDepth: f32,
    pub maxDepth: f32,
}

#[repr(C)]
pub struct Rect2D {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
pub struct PipelineViewportStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub viewportCount: u32,
    pub pViewports: *const Viewport,
    pub scissorCount: u32,
    pub pScissors: *const Rect2D,
}

#[repr(C)]
pub struct PipelineRasterizationStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub depthClampEnable: u32,
    pub rasterizerDiscardEnable: u32,
    pub polygonMode: u32,
    pub cullMode: u32,
    pub frontFace: u32,
    pub depthBiasEnable: u32,
    pub depthBiasConstantFactor: f32,
    pub depthBiasClamp: f32,
    pub depthBiasSlopeFactor: f32,
    pub lineWidth: f32,
}

#[repr(C)]
pub struct PipelineMultisampleStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub rasterizationSamples: u32,
    pub sampleShadingEnable: u32,
    pub minSampleShading: f32,
    pub pSampleMask: *const u32,
    pub alphaToCoverageEnable: u32,
    pub alphaToOneEnable: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct StencilOpState {
    pub failOp: u32,
    pub passOp: u32,
    pub depthFailOp: u32,
    pub compareOp: u32,
    pub compareMask: u32,
    pub writeMask: u32,
    pub reference: u32,
}

#[repr(C)]
pub struct PipelineDepthStencilStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub depthTestEnable: u32,
    pub depthWriteEnable: u32,
    pub depthCompareOp: u32,
    pub depthBoundsTestEnable: u32,
    pub stencilTestEnable: u32,
    pub front: StencilOpState,
    pub back: StencilOpState,
    pub minDepthBounds: f32,
    pub maxDepthBounds: f32,
}

#[repr(C)]
pub struct PipelineColorBlendAttachmentState {
    pub blendEnable: u32,
    pub srcColorBlendFactor: u32,
    pub dstColorBlendFactor: u32,
    pub colorBlendOp: u32,
    pub srcAlphaBlendFactor: u32,
    pub dstAlphaBlendFactor: u32,
    pub alphaBlendOp: u32,
    pub colorWriteMask: u32,
}

#[repr(C)]
pub struct PipelineColorBlendStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub logicOpEnable: u32,
    pub logicOp: u32,
    pub attachmentCount: u32,
    pub pAttachments: *const PipelineColorBlendAttachmentState,
    pub blendConstants: [f32; 4],
}

#[repr(C)]
pub struct GraphicsPipelineCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub stageCount: u32,
    pub pStages: *const PipelineShaderStageCreateInfo,
    pub pVertexInputState: *const PipelineVertexInputStateCreateInfo,
    pub pInputAssemblyState: *const PipelineInputAssemblyStateCreateInfo,
    pub pTessellationState: *const c_void,
    pub pViewportState: *const PipelineViewportStateCreateInfo,
    pub pRasterizationState: *const PipelineRasterizationStateCreateInfo,
    pub pMultisampleState: *const PipelineMultisampleStateCreateInfo,
    pub pDepthStencilState: *const PipelineDepthStencilStateCreateInfo,
    pub pColorBlendState: *const PipelineColorBlendStateCreateInfo,
    pub pDynamicState: *const c_void,
    pub layout: NonDispatchable,
    pub renderPass: NonDispatchable,
    pub subpass: u32,
    pub basePipelineHandle: NonDispatchable,
    pub basePipelineIndex: i32,
}

#[repr(C)]
pub struct RenderPassBeginInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub renderPass: NonDispatchable,
    pub framebuffer: NonDispatchable,
    pub renderArea: Rect2D,
    pub clearValueCount: u32,
    pub pClearValues: *const c_void,
}

#[repr(C)]
pub struct ImageSubresourceLayers {
    pub aspectMask: u32,
    pub mipLevel: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
pub struct BufferImageCopy {
    pub bufferOffset: u64,
    pub bufferRowLength: u32,
    pub bufferImageHeight: u32,
    pub imageSubresource: ImageSubresourceLayers,
    pub imageOffset: [i32; 3],
    pub imageExtent: Extent3D,
}

#[repr(C)]
pub struct ImageMemoryBarrier {
    pub sType: u32,
    pub pNext: *const c_void,
    pub srcAccessMask: u32,
    pub dstAccessMask: u32,
    pub oldLayout: u32,
    pub newLayout: u32,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub image: NonDispatchable,
    pub subresourceRange: ImageSubresourceRange,
}

#[repr(C)]
pub struct SamplerCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub magFilter: u32,
    pub minFilter: u32,
    pub mipmapMode: u32,
    pub addressModeU: u32,
    pub addressModeV: u32,
    pub addressModeW: u32,
    pub mipLodBias: f32,
    pub anisotropyEnable: u32,
    pub maxAnisotropy: f32,
    pub compareEnable: u32,
    pub compareOp: u32,
    pub minLod: f32,
    pub maxLod: f32,
    pub borderColor: u32,
    pub unnormalizedCoordinates: u32,
}

#[repr(C)]
pub struct MemoryBarrier {
    pub sType: u32,
    pub pNext: *const c_void,
    pub srcAccessMask: u32,
    pub dstAccessMask: u32,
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
    GetPhysicalDeviceFeatures: fn(Handle, *mut u32);
    GetPhysicalDeviceProperties2: fn(Handle, *mut c_void);
    EnumerateDeviceExtensionProperties: fn(Handle, *const c_char, *mut u32, *mut c_void) -> VkResult;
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
    CreateSampler: fn(Handle, *const SamplerCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroySampler: fn(Handle, NonDispatchable, *const c_void);
    CreateImage: fn(Handle, *const ImageCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyImage: fn(Handle, NonDispatchable, *const c_void);
    GetImageMemoryRequirements: fn(Handle, NonDispatchable, *mut MemoryRequirements);
    BindImageMemory: fn(Handle, NonDispatchable, NonDispatchable, u64) -> VkResult;
    CreateImageView: fn(Handle, *const ImageViewCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyImageView: fn(Handle, NonDispatchable, *const c_void);
    CreateRenderPass: fn(Handle, *const RenderPassCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyRenderPass: fn(Handle, NonDispatchable, *const c_void);
    CreateFramebuffer: fn(Handle, *const FramebufferCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroyFramebuffer: fn(Handle, NonDispatchable, *const c_void);
    CreateGraphicsPipelines: fn(Handle, NonDispatchable, u32, *const GraphicsPipelineCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    CmdBeginRenderPass: fn(Handle, *const RenderPassBeginInfo, u32);
    CmdEndRenderPass: fn(Handle);
    CmdBindVertexBuffers: fn(Handle, u32, u32, *const NonDispatchable, *const u64);
    CmdDraw: fn(Handle, u32, u32, u32, u32);
    CmdDrawIndexed: fn(Handle, u32, u32, u32, i32, u32);
    CmdBindIndexBuffer: fn(Handle, NonDispatchable, u64, u32);
    CmdCopyBufferToImage: fn(Handle, NonDispatchable, NonDispatchable, u32, u32, *const BufferImageCopy);
    CmdCopyImageToBuffer: fn(Handle, NonDispatchable, u32, NonDispatchable, u32, *const BufferImageCopy);
    CmdPipelineBarrier: fn(Handle, u32, u32, u32, u32, *const MemoryBarrier, u32, *const c_void, u32, *const ImageMemoryBarrier);
    CmdBlitImage: fn(Handle, NonDispatchable, u32, NonDispatchable, u32, u32, *const ImageBlit, u32);
    CmdClearColorImage: fn(Handle, NonDispatchable, u32, *const [f32; 4], u32, *const ImageSubresourceRange);
    CmdClearDepthStencilImage: fn(Handle, NonDispatchable, u32, *const ClearDepthStencilValue, u32, *const ImageSubresourceRange);
    ResetFences: fn(Handle, u32, *const NonDispatchable) -> VkResult;
    ResetCommandPool: fn(Handle, NonDispatchable, u32) -> VkResult;
    GetFenceStatus: fn(Handle, NonDispatchable) -> VkResult;
    ResetDescriptorPool: fn(Handle, NonDispatchable, u32) -> VkResult;
    CreateSemaphore: fn(Handle, *const SemaphoreCreateInfo, *const c_void, *mut NonDispatchable) -> VkResult;
    DestroySemaphore: fn(Handle, NonDispatchable, *const c_void);
}

// ----- Вывод на экран (`VK_KHR_surface`, `VK_KHR_win32_surface`, `VK_KHR_swapchain`) -----

pub const STRUCTURE_SEMAPHORE_CREATE_INFO: u32 = 9;
pub const STRUCTURE_SWAPCHAIN_CREATE_INFO: u32 = 1_000_001_000;
pub const STRUCTURE_PRESENT_INFO: u32 = 1_000_001_001;
pub const STRUCTURE_WIN32_SURFACE_CREATE_INFO: u32 = 1_000_009_000;

pub const LAYOUT_PRESENT_SOURCE: u32 = 1_000_001_002;
pub const PRESENT_MODE_IMMEDIATE: u32 = 0;
pub const PRESENT_MODE_MAILBOX: u32 = 1;
pub const PRESENT_MODE_FIFO: u32 = 2;
pub const COMPOSITE_ALPHA_OPAQUE: u32 = 0x1;
pub const COLOR_SPACE_SRGB_NONLINEAR: u32 = 0;
pub const FORMAT_B8G8R8A8_SRGB: u32 = 50;
pub const PIPELINE_STAGE_BOTTOM_OF_PIPE: u32 = 0x2000;
pub const COMMAND_POOL_RESET_COMMAND_BUFFER: u32 = 0x2;
pub const ERROR_OUT_OF_DATE: VkResult = -1_000_001_004;
pub const SUBOPTIMAL: VkResult = 1_000_001_003;

#[repr(C)]
pub struct SemaphoreCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
}

#[repr(C)]
pub struct ImageBlit {
    pub srcSubresource: ImageSubresourceLayers,
    pub srcOffsets: [[i32; 3]; 2],
    pub dstSubresource: ImageSubresourceLayers,
    pub dstOffsets: [[i32; 3]; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Extent2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SurfaceCapabilities {
    pub minImageCount: u32,
    pub maxImageCount: u32,
    pub currentExtent: Extent2D,
    pub minImageExtent: Extent2D,
    pub maxImageExtent: Extent2D,
    pub maxImageArrayLayers: u32,
    pub supportedTransforms: u32,
    pub currentTransform: u32,
    pub supportedCompositeAlpha: u32,
    pub supportedUsageFlags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SurfaceFormat {
    pub format: u32,
    pub colorSpace: u32,
}

#[repr(C)]
pub struct Win32SurfaceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub hinstance: *mut c_void,
    pub hwnd: *mut c_void,
}

#[repr(C)]
pub struct SwapchainCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub surface: NonDispatchable,
    pub minImageCount: u32,
    pub imageFormat: u32,
    pub imageColorSpace: u32,
    pub imageExtent: Extent2D,
    pub imageArrayLayers: u32,
    pub imageUsage: u32,
    pub imageSharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub preTransform: u32,
    pub compositeAlpha: u32,
    pub presentMode: u32,
    pub clipped: u32,
    pub oldSwapchain: NonDispatchable,
}

#[repr(C)]
pub struct PresentInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const NonDispatchable,
    pub swapchainCount: u32,
    pub pSwapchains: *const NonDispatchable,
    pub pImageIndices: *const u32,
    pub pResults: *mut VkResult,
}

/// Функции вывода на экран. Их может не быть (нет расширений) — тогда их нет вовсе.
pub struct PresentFunctions {
    pub CreateWin32SurfaceKHR: unsafe extern "system" fn(
        Handle,
        *const Win32SurfaceCreateInfo,
        *const c_void,
        *mut NonDispatchable,
    ) -> VkResult,
    pub DestroySurfaceKHR: unsafe extern "system" fn(Handle, NonDispatchable, *const c_void),
    pub GetPhysicalDeviceSurfaceSupportKHR:
        unsafe extern "system" fn(Handle, u32, NonDispatchable, *mut u32) -> VkResult,
    pub GetPhysicalDeviceSurfaceCapabilitiesKHR:
        unsafe extern "system" fn(Handle, NonDispatchable, *mut SurfaceCapabilities) -> VkResult,
    pub GetPhysicalDeviceSurfaceFormatsKHR: unsafe extern "system" fn(
        Handle,
        NonDispatchable,
        *mut u32,
        *mut SurfaceFormat,
    ) -> VkResult,
    pub GetPhysicalDeviceSurfacePresentModesKHR:
        unsafe extern "system" fn(Handle, NonDispatchable, *mut u32, *mut u32) -> VkResult,
    pub CreateSwapchainKHR: unsafe extern "system" fn(
        Handle,
        *const SwapchainCreateInfo,
        *const c_void,
        *mut NonDispatchable,
    ) -> VkResult,
    pub DestroySwapchainKHR: unsafe extern "system" fn(Handle, NonDispatchable, *const c_void),
    pub GetSwapchainImagesKHR: unsafe extern "system" fn(
        Handle,
        NonDispatchable,
        *mut u32,
        *mut NonDispatchable,
    ) -> VkResult,
    pub AcquireNextImageKHR: unsafe extern "system" fn(
        Handle,
        NonDispatchable,
        u64,
        NonDispatchable,
        NonDispatchable,
        *mut u32,
    ) -> VkResult,
    pub QueuePresentKHR: unsafe extern "system" fn(Handle, *const PresentInfo) -> VkResult,
}

impl PresentFunctions {
    /// Берёт функции вывода у драйвера; ошибка — какой-то нет.
    ///
    /// # Safety
    /// `get` должна быть настоящей `vkGetInstanceProcAddr`, `instance` — живым.
    // Тип каждой функции — тип её поля в структуре.
    #[allow(clippy::missing_transmute_annotations)]
    pub unsafe fn load(
        get: GetInstanceProcAddr,
        instance: Handle,
    ) -> Result<PresentFunctions, String> {
        macro_rules! take {
            ($name:literal) => {{
                // SAFETY: имя кончается нулём; драйвер отдаёт адрес функции с этой подписью.
                let address = unsafe { get(instance, concat!($name, "\0").as_ptr().cast()) };
                if address.is_null() {
                    return Err(format!("the Vulkan driver has no `{}`", $name));
                }
                // SAFETY: подпись — из спецификации Vulkan; размер указателя тот же.
                unsafe { std::mem::transmute::<*const c_void, _>(address) }
            }};
        }
        Ok(PresentFunctions {
            CreateWin32SurfaceKHR: take!("vkCreateWin32SurfaceKHR"),
            DestroySurfaceKHR: take!("vkDestroySurfaceKHR"),
            GetPhysicalDeviceSurfaceSupportKHR: take!("vkGetPhysicalDeviceSurfaceSupportKHR"),
            GetPhysicalDeviceSurfaceCapabilitiesKHR: take!(
                "vkGetPhysicalDeviceSurfaceCapabilitiesKHR"
            ),
            GetPhysicalDeviceSurfaceFormatsKHR: take!("vkGetPhysicalDeviceSurfaceFormatsKHR"),
            GetPhysicalDeviceSurfacePresentModesKHR: take!(
                "vkGetPhysicalDeviceSurfacePresentModesKHR"
            ),
            CreateSwapchainKHR: take!("vkCreateSwapchainKHR"),
            DestroySwapchainKHR: take!("vkDestroySwapchainKHR"),
            GetSwapchainImagesKHR: take!("vkGetSwapchainImagesKHR"),
            AcquireNextImageKHR: take!("vkAcquireNextImageKHR"),
            QueuePresentKHR: take!("vkQueuePresentKHR"),
        })
    }
}
