// Host test with Vulkan headers only. Run from vulkan/ with
// c++ -std=c++17 tests/front_buffer_compression_test.cpp -o /tmp/front-buffer && /tmp/front-buffer
#include "../front_buffer_compression.h"

#include <cassert>
#include <cstring>
#include <initializer_list>

using vkr::FrontBufferCompression;

static void bothFeaturesAreRequired() {
    static VkBool32 image, swapchain;
    for (image = 0; image <= 1; ++image) {
        for (swapchain = 0; swapchain <= 1; ++swapchain) {
            FrontBufferCompression control;
            control.query([](VkPhysicalDevice, VkPhysicalDeviceFeatures2* features) {
                assert(features->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2);
                auto* images = static_cast<VkPhysicalDeviceImageCompressionControlFeaturesEXT*>(features->pNext);
                assert(images->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_COMPRESSION_CONTROL_FEATURES_EXT);
                auto* chains = static_cast<VkPhysicalDeviceImageCompressionControlSwapchainFeaturesEXT*>(images->pNext);
                assert(chains->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_COMPRESSION_CONTROL_SWAPCHAIN_FEATURES_EXT);
                images->imageCompressionControl = image;
                chains->imageCompressionControlSwapchain = swapchain;
            }, VK_NULL_HANDLE);
            assert(control.enabled == (image && swapchain));
        }
    }
}

static void createSwapchain(bool enabled, VkPresentModeKHR mode, VkResult first, VkResult retry = VK_SUCCESS) {
    FrontBufferCompression compression;
    compression.enabled = enabled;
    VkImageFormatListCreateInfo formats {VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO};
    VkSwapchainCreateInfoKHR info {VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};
    info.pNext = &formats;
    info.oldSwapchain = reinterpret_cast<VkSwapchainKHR>(1);
    info.imageFormat = VK_FORMAT_A2B10G10R10_UNORM_PACK32;
    info.presentMode = mode;
    info.minImageCount = mode == VK_PRESENT_MODE_SHARED_CONTINUOUS_REFRESH_KHR ? 1 : 5;
    const bool request = enabled && mode == VK_PRESENT_MODE_SHARED_CONTINUOUS_REFRESH_KHR;
    int calls = 0, refusals = 0;
    const auto create = [&](const VkSwapchainCreateInfoKHR& attempt) {
        assert(attempt.presentMode == mode && attempt.minImageCount == info.minImageCount);
        assert(attempt.imageFormat == info.imageFormat);
        assert(attempt.oldSwapchain == (calls ? VK_NULL_HANDLE : info.oldSwapchain));
        if (request && calls == 0) {
            const auto* control = static_cast<const VkImageCompressionControlEXT*>(attempt.pNext);
            assert(control->sType == VK_STRUCTURE_TYPE_IMAGE_COMPRESSION_CONTROL_EXT);
            assert(control->flags == VK_IMAGE_COMPRESSION_DISABLED_EXT && control->pNext == &formats);
            assert(!control->pFixedRateFlags && !control->compressionControlPlaneCount);
        } else {
            assert(attempt.pNext == &formats);
        }
        return ++calls == 1 ? first : retry;
    };
    const VkResult result = compression.create(info, create, [&](VkResult error) {
        assert(error == first && calls == 1);
        ++refusals;
    });
    const bool fallback = request && first != VK_SUCCESS && first != VK_ERROR_DEVICE_LOST;
    assert(calls == (fallback ? 2 : 1) && refusals == (fallback ? 1 : 0));
    assert(result == (fallback ? retry : first));
}

static void chainLinksBothFeatureStructs() {
    FrontBufferCompression control;
    control.images.pNext = nullptr;
    int sentinel = 0;
    control.swapchains.pNext = &sentinel;
    void* head = control.chain(nullptr);
    assert(head == &control.images);
    assert(control.images.pNext == &control.swapchains);
    assert(control.swapchains.pNext == nullptr);
    head = control.chain(&sentinel);
    assert(head == &control.images);
    assert(control.images.pNext == &control.swapchains);
    assert(control.swapchains.pNext == &sentinel);
}

static void onlyReportDisabledWhenConfirmed() {
    static VkImageCompressionFlagsEXT flags;
    static bool writeFlags = true;
    const auto query = [](VkDevice, VkImage, const VkImageSubresource2EXT* subresource, VkSubresourceLayout2EXT* layout) {
        assert(subresource->imageSubresource.aspectMask == VK_IMAGE_ASPECT_COLOR_BIT);
        auto* properties = static_cast<VkImageCompressionPropertiesEXT*>(layout->pNext);
        assert(properties->sType == VK_STRUCTURE_TYPE_IMAGE_COMPRESSION_PROPERTIES_EXT);
        assert(properties->imageCompressionFlags == VK_IMAGE_COMPRESSION_FLAG_BITS_MAX_ENUM_EXT);
        if (writeFlags) properties->imageCompressionFlags = flags;
    };
    FrontBufferCompression compression;
    auto state = [&] { return compression.reported(query, VK_NULL_HANDLE, VK_NULL_HANDLE); };
    auto detail = [&] { return compression.report(query, VK_NULL_HANDLE, VK_NULL_HANDLE); };
    flags = VK_IMAGE_COMPRESSION_DISABLED_EXT;
    assert(!strcmp(state(), "unknown"));
    compression.enabled = true;
    assert(!strcmp(compression.reported(nullptr, VK_NULL_HANDLE, VK_NULL_HANDLE), "unknown"));

    // Untouched pNext must report unknown / DefaultOrUnknown rather than aliasing VK_IMAGE_COMPRESSION_DEFAULT_EXT (0).
    writeFlags = false;
    auto untouched = detail();
    assert(!strcmp(untouched.label, "unknown")
           && untouched.state == FrontBufferCompression::State::DefaultOrUnknown
           && !untouched.disabledConfirmed
           && !untouched.compressionConfirmedActive
           && untouched.compressionMayBeActive());

    writeFlags = true;
    flags = VK_IMAGE_COMPRESSION_DISABLED_EXT;
    auto disabled = detail();
    assert(!strcmp(disabled.label, "disabled")
           && disabled.state == FrontBufferCompression::State::ConfirmedDisabled
           && disabled.disabledConfirmed
           && !disabled.compressionConfirmedActive
           && !disabled.compressionMayBeActive());

    // Default behavior must be classified as DefaultOrUnknown (may be active), NOT ConfirmedActive.
    flags = VK_IMAGE_COMPRESSION_DEFAULT_EXT;
    auto def = detail();
    assert(strstr(def.label, "default")
           && def.state == FrontBufferCompression::State::DefaultOrUnknown
           && !def.disabledConfirmed
           && !def.compressionConfirmedActive
           && def.compressionMayBeActive());

    flags = VK_IMAGE_COMPRESSION_FIXED_RATE_DEFAULT_EXT;
    auto fixedDef = detail();
    assert(strstr(fixedDef.label, "fixed rate")
           && fixedDef.state == FrontBufferCompression::State::ConfirmedActive
           && !fixedDef.disabledConfirmed
           && fixedDef.compressionConfirmedActive
           && fixedDef.compressionMayBeActive());

    flags = VK_IMAGE_COMPRESSION_FIXED_RATE_EXPLICIT_EXT;
    auto fixed = detail();
    assert(!strcmp(fixed.label, "fixed rate")
           && fixed.state == FrontBufferCompression::State::ConfirmedActive
           && !fixed.disabledConfirmed
           && fixed.compressionConfirmedActive
           && fixed.compressionMayBeActive());

    // compressionUnconfirmed is true only when shared front-buffer mode is active,
    // compression disable was requested (enabled), and the driver did not confirm disabled.
    assert(!compression.compressionUnconfirmed(false, fixed));
    assert(!compression.compressionUnconfirmed(false, def));
    assert(!compression.compressionUnconfirmed(true, disabled));
    assert(compression.compressionUnconfirmed(true, untouched));
    assert(compression.compressionUnconfirmed(true, def));
    assert(compression.compressionUnconfirmed(true, fixedDef));
    assert(compression.compressionUnconfirmed(true, fixed));

    FrontBufferCompression unavailable;
    assert(!unavailable.compressionUnconfirmed(true, fixed));
    assert(!unavailable.compressionUnconfirmed(true, def));
    assert(!unavailable.compressionUnconfirmed(true, untouched));
}

int main() {
    bothFeaturesAreRequired();
    chainLinksBothFeatureStructs();
    for (auto mode : {VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_MAILBOX_KHR}) {
        createSwapchain(true, mode, VK_ERROR_INITIALIZATION_FAILED);
    }
    constexpr auto shared = VK_PRESENT_MODE_SHARED_CONTINUOUS_REFRESH_KHR;
    createSwapchain(false, shared, VK_ERROR_INITIALIZATION_FAILED);
    createSwapchain(true, shared, VK_SUCCESS);
    createSwapchain(true, shared, VK_ERROR_DEVICE_LOST);
    createSwapchain(true, shared, VK_ERROR_FORMAT_NOT_SUPPORTED);
    createSwapchain(true, shared, VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR);
    onlyReportDisabledWhenConfirmed();
}
