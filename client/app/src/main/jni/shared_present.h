#pragma once

#include <vulkan/vulkan.h>

// Only the first draw may transition a continuous-refresh swapchain image.
// All later draws, including Frame Warp redraws, must leave its layout alone.
inline void beginSharedPresent(PFN_vkCmdPipelineBarrier barrier, VkCommandBuffer cmd, VkImage image) {
    VkImageMemoryBarrier first {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
    first.dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
    first.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    first.newLayout = VK_IMAGE_LAYOUT_SHARED_PRESENT_KHR;
    first.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    first.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    first.image = image;
    first.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    barrier(cmd, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
            VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
            0, 0, nullptr, 0, nullptr, 1, &first);
}
