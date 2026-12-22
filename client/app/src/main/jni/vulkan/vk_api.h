#pragma once

// Vulkan is loaded at runtime (not every device has a Vulkan driver, and the app also runs on API 25),
// so every entry point is called through these function pointers.

#define VK_NO_PROTOTYPES
#define VK_USE_PLATFORM_ANDROID_KHR
#include <vulkan/vulkan.h>

#include <cstdint>
#include <string>

#define VK_GLOBAL_FUNCTIONS(X) \
    X(vkCreateInstance) \
    X(vkEnumerateInstanceExtensionProperties) \
    X(vkEnumerateInstanceVersion)

#define VK_INSTANCE_FUNCTIONS(X) \
    X(vkDestroyInstance) \
    X(vkEnumeratePhysicalDevices) \
    X(vkGetPhysicalDeviceProperties) \
    X(vkGetPhysicalDeviceFeatures2) \
    X(vkGetPhysicalDeviceProperties2) \
    X(vkGetPhysicalDeviceMemoryProperties) \
    X(vkGetPhysicalDeviceFormatProperties) \
    X(vkGetPhysicalDeviceQueueFamilyProperties) \
    X(vkEnumerateDeviceExtensionProperties) \
    X(vkCreateDevice) \
    X(vkGetDeviceProcAddr) \
    X(vkCreateAndroidSurfaceKHR) \
    X(vkDestroySurfaceKHR) \
    X(vkGetPhysicalDeviceSurfaceSupportKHR) \
    X(vkGetPhysicalDeviceSurfaceCapabilitiesKHR) \
    X(vkGetPhysicalDeviceSurfaceFormatsKHR) \
    X(vkGetPhysicalDeviceSurfacePresentModesKHR)

#define VK_DEVICE_FUNCTIONS(X) \
    X(vkDestroyDevice) \
    X(vkGetDeviceQueue) \
    X(vkDeviceWaitIdle) \
    X(vkCreateSwapchainKHR) \
    X(vkDestroySwapchainKHR) \
    X(vkGetSwapchainImagesKHR) \
    X(vkAcquireNextImageKHR) \
    X(vkQueuePresentKHR) \
    X(vkQueueSubmit) \
    X(vkCreateImage) \
    X(vkDestroyImage) \
    X(vkCreateImageView) \
    X(vkDestroyImageView) \
    X(vkAllocateMemory) \
    X(vkFreeMemory) \
    X(vkBindImageMemory) \
    X(vkGetImageMemoryRequirements) \
    X(vkGetAndroidHardwareBufferPropertiesANDROID) \
    X(vkCreateSamplerYcbcrConversion) \
    X(vkDestroySamplerYcbcrConversion) \
    X(vkCreateSampler) \
    X(vkDestroySampler) \
    X(vkCreateDescriptorSetLayout) \
    X(vkDestroyDescriptorSetLayout) \
    X(vkCreateDescriptorPool) \
    X(vkDestroyDescriptorPool) \
    X(vkAllocateDescriptorSets) \
    X(vkFreeDescriptorSets) \
    X(vkUpdateDescriptorSets) \
    X(vkCreatePipelineLayout) \
    X(vkDestroyPipelineLayout) \
    X(vkCreateShaderModule) \
    X(vkDestroyShaderModule) \
    X(vkCreateGraphicsPipelines) \
    X(vkDestroyPipeline) \
    X(vkCreateRenderPass) \
    X(vkDestroyRenderPass) \
    X(vkCreateFramebuffer) \
    X(vkDestroyFramebuffer) \
    X(vkCreateCommandPool) \
    X(vkDestroyCommandPool) \
    X(vkAllocateCommandBuffers) \
    X(vkFreeCommandBuffers) \
    X(vkResetCommandBuffer) \
    X(vkBeginCommandBuffer) \
    X(vkEndCommandBuffer) \
    X(vkCmdPipelineBarrier) \
    X(vkCmdBeginRenderPass) \
    X(vkCmdEndRenderPass) \
    X(vkCmdBindPipeline) \
    X(vkCmdBindDescriptorSets) \
    X(vkCmdPushConstants) \
    X(vkCmdDraw) \
    X(vkCmdSetViewport) \
    X(vkCmdSetScissor) \
    X(vkCreateFence) \
    X(vkDestroyFence) \
    X(vkWaitForFences) \
    X(vkResetFences) \
    X(vkCreateSemaphore) \
    X(vkDestroySemaphore)

// Present only when the device extension that provides them is enabled, or (timeline
// semaphores) on Vulkan 1.2 devices. The query pool functions and vkGetFenceStatus are core,
// but nothing depends on them (only traces use the queries, and a fence can be waited on
// instead), so a device missing one still renders.
#define VK_OPTIONAL_DEVICE_FUNCTIONS(X) \
    X(vkGetSwapchainStatusKHR) \
    X(vkGetImageSubresourceLayout2EXT) \
    X(vkSetHdrMetadataEXT) \
    X(vkGetPastPresentationTimingGOOGLE) \
    X(vkImportSemaphoreFdKHR) \
    X(vkWaitSemaphores) \
    X(vkGetFenceStatus) \
    X(vkCreateQueryPool) \
    X(vkDestroyQueryPool) \
    X(vkGetQueryPoolResults) \
    X(vkCmdResetQueryPool) \
    X(vkCmdWriteTimestamp) \
    X(vkGetMemoryFdKHR) \
    X(vkCreateBuffer) \
    X(vkDestroyBuffer) \
    X(vkGetBufferMemoryRequirements) \
    X(vkBindBufferMemory) \
    X(vkCreateComputePipelines) \
    X(vkCmdDispatch) \
    X(vkMapMemory) \
    X(vkUnmapMemory) \
    X(vkCmdCopyBufferToImage)

#define VK_DECLARE_FUNCTION(name) PFN_##name name = nullptr;

// Shared custom Vulkan driver loader opened on demand via libadrenotools.so (arm64 only).
// Kept alive for the life of the process and shared with libpyrowave-renderer.so so namespaces
// and ICD handles are never duplicated or unloaded while in use.
struct CustomVulkanDriver {
    void* library = nullptr;
    uint32_t* loaded = nullptr;
    const char* error = nullptr;
    char openError[512] = {};

    bool usingRequestedDriver() const {
        return loaded != nullptr && __atomic_load_n(loaded, __ATOMIC_ACQUIRE) == 1u;
    }

    bool customNotVulkan() const {
        return loaded != nullptr && __atomic_load_n(loaded, __ATOMIC_ACQUIRE) == 2u;
    }

    const char* errorMessage() const {
        if (loaded != nullptr) {
            // Pair acquire load with hook_impl / driver.cpp release store so error text is visible.
            (void)__atomic_load_n(loaded, __ATOMIC_ACQUIRE);
        }
        return (error != nullptr && error[0] != '\0') ? error : openError;
    }
};

// Opens or reuses the process-wide cached custom Vulkan loader. Never dlopens libadrenotools.so
// when callers use the system driver (custom == nullptr).
CustomVulkanDriver* openCustomVulkanDriver(const std::string& hooks,
                                           const std::string& directory,
                                           const std::string& name);

struct VkApi {
    CustomVulkanDriver* custom = nullptr;
    PFN_vkGetInstanceProcAddr vkGetInstanceProcAddr = nullptr;
    VK_GLOBAL_FUNCTIONS(VK_DECLARE_FUNCTION)
    VK_INSTANCE_FUNCTIONS(VK_DECLARE_FUNCTION)
    VK_DEVICE_FUNCTIONS(VK_DECLARE_FUNCTION)
    VK_OPTIONAL_DEVICE_FUNCTIONS(VK_DECLARE_FUNCTION)

    // Loads libvulkan.so, or the custom driver's hooked loader when customDriver != nullptr
    bool loadGlobal(CustomVulkanDriver* customDriver = nullptr);
    bool usingRequestedDriver() const {
        return custom == nullptr || custom->usingRequestedDriver();
    }
    bool customNotVulkan() const {
        return custom != nullptr && custom->customNotVulkan();
    }
    const char* customDriverError() const {
        return custom != nullptr ? custom->errorMessage() : "";
    }
    bool loadInstance(VkInstance instance);
    bool loadDevice(VkDevice device);
};
