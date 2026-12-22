#pragma once

#include <vulkan/vulkan.h>

namespace vkr {

// A scan crossing a tile while the GPU updates its compression metadata can
// show blocks along the tear. Only the single shared image needs this request.
struct FrontBufferCompression {
    VkPhysicalDeviceImageCompressionControlFeaturesEXT images {
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_COMPRESSION_CONTROL_FEATURES_EXT};
    VkPhysicalDeviceImageCompressionControlSwapchainFeaturesEXT swapchains {
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_COMPRESSION_CONTROL_SWAPCHAIN_FEATURES_EXT};
    bool enabled = false;

    void query(PFN_vkGetPhysicalDeviceFeatures2 getFeatures, VkPhysicalDevice device) {
        VkPhysicalDeviceFeatures2 features {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2};
        features.pNext = &images;
        images.pNext = &swapchains;
        swapchains.pNext = nullptr;
        getFeatures(device, &features);
        enabled = images.imageCompressionControl && swapchains.imageCompressionControlSwapchain;
    }

    // Re-links both feature structs explicitly on every vkCreateDevice attempt so
    // retries never drop imageCompressionControlSwapchain from the pNext chain.
    void* chain(void* tail = nullptr) {
        images.pNext = &swapchains;
        swapchains.pNext = tail;
        return &images;
    }

    // Keep the original chain and present mode for the retry. Even a failed
    // vkCreateSwapchainKHR retires oldSwapchain, so it cannot be passed twice.
    template <class Create, class Refused>
    VkResult create(VkSwapchainCreateInfoKHR info, Create&& createSwapchain, Refused&& refused) const {
        if (enabled && info.presentMode == VK_PRESENT_MODE_SHARED_CONTINUOUS_REFRESH_KHR) {
            VkImageCompressionControlEXT control {VK_STRUCTURE_TYPE_IMAGE_COMPRESSION_CONTROL_EXT};
            control.flags = VK_IMAGE_COMPRESSION_DISABLED_EXT;
            control.pNext = info.pNext;
            info.pNext = &control;
            const VkResult result = createSwapchain(info);
            if (result == VK_SUCCESS || result == VK_ERROR_DEVICE_LOST) return result;
            refused(result);
            info.pNext = control.pNext;
            info.oldSwapchain = VK_NULL_HANDLE;
        }
        return createSwapchain(info);
    }

    enum class State {
        DefaultOrUnknown,
        ConfirmedDisabled,
        ConfirmedActive,
    };

    struct Report {
        const char* label = "unknown";
        State state = State::DefaultOrUnknown;
        bool disabledConfirmed = false;
        bool compressionConfirmedActive = false;

        bool compressionMayBeActive() const {
            return state != State::ConfirmedDisabled;
        }
    };

    Report report(PFN_vkGetImageSubresourceLayout2EXT getLayout, VkDevice device, VkImage image) const {
        if (!enabled || !getLayout) return {};
        VkImageSubresource2EXT subresource {VK_STRUCTURE_TYPE_IMAGE_SUBRESOURCE_2_EXT};
        subresource.imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        VkImageCompressionPropertiesEXT properties {VK_STRUCTURE_TYPE_IMAGE_COMPRESSION_PROPERTIES_EXT};
        // Sentinel so an unpopulated pNext struct does not alias VK_IMAGE_COMPRESSION_DEFAULT_EXT (0).
        properties.imageCompressionFlags = VK_IMAGE_COMPRESSION_FLAG_BITS_MAX_ENUM_EXT;
        VkSubresourceLayout2EXT layout {VK_STRUCTURE_TYPE_SUBRESOURCE_LAYOUT_2_EXT};
        layout.pNext = &properties;
        getLayout(device, image, &subresource, &layout);
        switch (properties.imageCompressionFlags) {
            case VK_IMAGE_COMPRESSION_DISABLED_EXT:
                return {"disabled", State::ConfirmedDisabled, true, false};
            case VK_IMAGE_COMPRESSION_DEFAULT_EXT:
                return {"default (lossless compression possible)", State::DefaultOrUnknown, false, false};
            case VK_IMAGE_COMPRESSION_FIXED_RATE_DEFAULT_EXT:
                return {"fixed rate (default)", State::ConfirmedActive, false, true};
            case VK_IMAGE_COMPRESSION_FIXED_RATE_EXPLICIT_EXT:
                return {"fixed rate", State::ConfirmedActive, false, true};
            default:
                return {};
        }
    }

    const char* reported(PFN_vkGetImageSubresourceLayout2EXT getLayout, VkDevice device, VkImage image) const {
        return report(getLayout, device, image).label;
    }

    // True only when shared front-buffer presentation is active, compression disable was
    // requested (both extensions enabled), and the driver did not confirm compression disabled.
    bool compressionUnconfirmed(bool sharedActive, const Report& r) const {
        return sharedActive && enabled && r.compressionMayBeActive();
    }
};

}  // namespace vkr
