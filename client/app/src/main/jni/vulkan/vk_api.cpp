#include "vk_api.h"

#include <cstdio>
#include <dlfcn.h>
#include <android/log.h>

#if defined(__aarch64__)
#include <adrenotools/driver.h>
#include <map>
#include <memory>
#include <mutex>
#include <utility>
#endif

#define LOG_TAG "VulkanRenderer"
#define ALOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

CustomVulkanDriver* openCustomVulkanDriver(const std::string& hooks,
                                           const std::string& directory,
                                           const std::string& name) {
#if defined(__aarch64__)
    static std::mutex mutex;
    static void* adrenotools = nullptr;
    static std::map<std::pair<std::string, std::string>, std::unique_ptr<CustomVulkanDriver>> drivers;
    std::lock_guard<std::mutex> lock(mutex);
    auto& entry = drivers[std::make_pair(directory, name)];
    if (!entry) {
        entry = std::make_unique<CustomVulkanDriver>();
        // Only dlopen libadrenotools.so when a custom driver is actually requested; system-driver
        // streams never touch its linker namespace resolver.
        if (!adrenotools) {
            adrenotools = dlopen("libadrenotools.so", RTLD_NOW | RTLD_LOCAL);
        }
        auto openCached = adrenotools == nullptr ? nullptr :
                reinterpret_cast<decltype(&adrenotools_open_cached_custom_libvulkan)>(
                        dlsym(adrenotools, "adrenotools_open_cached_custom_libvulkan"));
        if (!adrenotools) {
            const char* err = dlerror();
            snprintf(entry->openError, sizeof(entry->openError), "libadrenotools.so: %s", err ? err : "not found");
        } else if (!openCached) {
            snprintf(entry->openError, sizeof(entry->openError),
                     "libadrenotools.so has no adrenotools_open_cached_custom_libvulkan");
        } else {
            adrenotools_custom_driver_handle handle {};
            openCached(RTLD_NOW | RTLD_LOCAL, hooks.c_str(), directory.c_str(), name.c_str(), &handle);
            entry->library = handle.library;
            entry->loaded = handle.loaded;
            entry->error = handle.error;
            if (!entry->library && entry->errorMessage()[0] == '\0') {
                snprintf(entry->openError, sizeof(entry->openError),
                         "adrenotools could not open the system Vulkan loader with its hooks");
            }
        }
    }
    return entry.get();
#else
    (void) hooks;
    (void) directory;
    (void) name;
    return nullptr;
#endif
}

bool VkApi::loadGlobal(CustomVulkanDriver* customDriver) {
    custom = customDriver;
    vkGetInstanceProcAddr = nullptr;
    vkCreateInstance = nullptr;
    vkEnumerateInstanceExtensionProperties = nullptr;
    vkEnumerateInstanceVersion = nullptr;

    void* lib = nullptr;
    if (customDriver != nullptr) {
        lib = customDriver->library;
        if (!lib) {
            ALOGE("Custom Vulkan loader unavailable: %s",
                  customDriver->errorMessage()[0] ? customDriver->errorMessage() : "unknown error");
            return false;
        }
    } else {
        // The system loader stays loaded for the life of the process
        static void* systemLib = dlopen("libvulkan.so", RTLD_NOW | RTLD_LOCAL);
        lib = systemLib;
        if (!lib) {
            ALOGE("libvulkan.so not available");
            return false;
        }
    }

    vkGetInstanceProcAddr = reinterpret_cast<PFN_vkGetInstanceProcAddr>(dlsym(lib, "vkGetInstanceProcAddr"));
    if (!vkGetInstanceProcAddr) {
        ALOGE("vkGetInstanceProcAddr not found");
        return false;
    }

#define VK_LOAD_GLOBAL(name) \
    name = reinterpret_cast<PFN_##name>(vkGetInstanceProcAddr(VK_NULL_HANDLE, #name));
    VK_GLOBAL_FUNCTIONS(VK_LOAD_GLOBAL)
#undef VK_LOAD_GLOBAL

    // vkEnumerateInstanceVersion is missing on Vulkan 1.0 loaders, which we don't support
    if (!vkCreateInstance || !vkEnumerateInstanceExtensionProperties || !vkEnumerateInstanceVersion) {
        ALOGE("Vulkan 1.1 loader not available");
        return false;
    }
    return true;
}

bool VkApi::loadInstance(VkInstance instance) {
    bool ok = true;
#define VK_LOAD_INSTANCE(name) \
    name = reinterpret_cast<PFN_##name>(vkGetInstanceProcAddr(instance, #name)); \
    if (!name) { ALOGE("Missing Vulkan function %s", #name); ok = false; }
    VK_INSTANCE_FUNCTIONS(VK_LOAD_INSTANCE)
#undef VK_LOAD_INSTANCE
    return ok;
}

bool VkApi::loadDevice(VkDevice device) {
    bool ok = true;
#define VK_LOAD_DEVICE(name) \
    name = reinterpret_cast<PFN_##name>(vkGetDeviceProcAddr(device, #name)); \
    if (!name) { ALOGE("Missing Vulkan function %s", #name); ok = false; }
    VK_DEVICE_FUNCTIONS(VK_LOAD_DEVICE)
#undef VK_LOAD_DEVICE

#define VK_LOAD_OPTIONAL(name) \
    name = reinterpret_cast<PFN_##name>(vkGetDeviceProcAddr(device, #name));
    VK_OPTIONAL_DEVICE_FUNCTIONS(VK_LOAD_OPTIONAL)
#undef VK_LOAD_OPTIONAL
    // Fall back to KHR / core 1.4 entry points if a driver only exposes those aliases.
    if (!vkGetImageSubresourceLayout2EXT) {
        vkGetImageSubresourceLayout2EXT = reinterpret_cast<PFN_vkGetImageSubresourceLayout2EXT>(
                vkGetDeviceProcAddr(device, "vkGetImageSubresourceLayout2KHR"));
    }
    if (!vkGetImageSubresourceLayout2EXT) {
        vkGetImageSubresourceLayout2EXT = reinterpret_cast<PFN_vkGetImageSubresourceLayout2EXT>(
                vkGetDeviceProcAddr(device, "vkGetImageSubresourceLayout2"));
    }
    // Before Vulkan 1.2, from VK_KHR_timeline_semaphore
    if (!vkWaitSemaphores) {
        vkWaitSemaphores = reinterpret_cast<PFN_vkWaitSemaphores>(vkGetDeviceProcAddr(device, "vkWaitSemaphoresKHR"));
    }
    return ok;
}
