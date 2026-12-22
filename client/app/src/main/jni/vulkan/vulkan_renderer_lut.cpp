// VulkanRenderer client-side 3D color LUT resources, staging upload, and pipeline management.

#include "vulkan_renderer_internal.h"

namespace vkr {

using namespace renderer_detail;

namespace {

struct LutUniformParams {
    float domainMinSize[4];  // xyz = domainMin, w = lutSize
    float domainInvSpan[4];  // xyz = 1.0 / (domainMax - domainMin), w = reserved
};
static_assert(sizeof(LutUniformParams) == 32, "LutUniformParams must match video_common.glsl UBO");

constexpr uint32_t kMinLutSize = 2;
constexpr uint32_t kMaxLutSize = 65;
constexpr float kMinDomainSpan = 1e-5f;

}  // namespace

void VulkanRenderer::publishLutStatus(int64_t revision, int state) {
    if (revision < 0) return;
    const uint64_t packed = (static_cast<uint64_t>(revision) << 2) | (static_cast<uint64_t>(state) & 3ULL);
    uint64_t current = lutStatusPacked_.load(std::memory_order_relaxed);
    while ((packed >> 2) >= (current >> 2) &&
           !lutStatusPacked_.compare_exchange_weak(current, packed, std::memory_order_release)) {
    }
}

void VulkanRenderer::setColorLut(uint32_t size, const float domainMin[3], const float domainMax[3],
                                 const uint8_t* rgba16f, size_t byteLen, bool forHdr, bool enabled,
                                 int64_t revision) {
    bool valid = domainMin && domainMax && rgba16f && size >= kMinLutSize && size <= kMaxLutSize;
    if (valid) {
        const size_t expectedBytes = static_cast<size_t>(size) * size * size * 8;
        if (byteLen != expectedBytes) {
            ALOGW("3D LUT upload ignored: unexpected byte length %zu (expected %zu)", byteLen, expectedBytes);
            valid = false;
        }
    }
    if (valid) {
        for (int c = 0; c < 3; ++c) {
            const float span = domainMax[c] - domainMin[c];
            if (!std::isfinite(domainMin[c]) || !std::isfinite(domainMax[c]) || !std::isfinite(span) ||
                    span < kMinDomainSpan || !std::isfinite(1.0f / span)) {
                ALOGW("3D LUT upload ignored: invalid domain bounds on channel %d", c);
                valid = false;
                break;
            }
        }
    }
    if (!valid) {
        {
            std::lock_guard<std::mutex> lock(mutex_);
            pendingLut_.hasUpdate = true;
            pendingLut_.clear = true;
            pendingLut_.fail = true;
            pendingLut_.enabledOnly = false;
            pendingLut_.revision = revision;
            pendingLut_.rgba16f.clear();
            pendingLut_.enabled = false;
        }
        wake(kWakeLut);
        return;
    }
    {
        std::lock_guard<std::mutex> lock(mutex_);
        pendingLut_.hasUpdate = true;
        pendingLut_.clear = false;
        pendingLut_.fail = false;
        pendingLut_.enabledOnly = false;
        pendingLut_.revision = revision;
        pendingLut_.size = size;
        memcpy(pendingLut_.domainMin, domainMin, sizeof(pendingLut_.domainMin));
        memcpy(pendingLut_.domainMax, domainMax, sizeof(pendingLut_.domainMax));
        pendingLut_.rgba16f.assign(rgba16f, rgba16f + byteLen);
        pendingLut_.forHdr = forHdr;
        pendingLut_.enabled = enabled;
    }
    wake(kWakeLut);
}

void VulkanRenderer::setColorLutEnabled(bool enabled) {
    {
        std::lock_guard<std::mutex> lock(mutex_);
        pendingLut_.enabled = enabled;
        if (!pendingLut_.hasUpdate) {
            pendingLut_.hasUpdate = true;
            pendingLut_.clear = false;
            pendingLut_.enabledOnly = true;
        }
    }
    wake(kWakeLut);
}

void VulkanRenderer::clearColorLut(int64_t revision) {
    {
        std::lock_guard<std::mutex> lock(mutex_);
        pendingLut_.hasUpdate = true;
        pendingLut_.clear = true;
        pendingLut_.fail = false;
        pendingLut_.enabledOnly = false;
        pendingLut_.revision = revision;
        pendingLut_.rgba16f.clear();
        pendingLut_.enabled = false;
    }
    wake(kWakeLut);
}

bool VulkanRenderer::lutActive() const {
    if (!lutUploaded_ || !lutEnabled_) {
        return false;
    }
    const bool effectiveHlg = hdrActive_ && outputHdr_ && config_.hdrTransfer == kHdrTransferHlg;
    if (effectiveHlg) {
        return false;
    }
    const bool effectivePq = hdrActive_ && outputHdr_ && config_.hdrTransfer == kHdrTransferPq;
    return effectivePq == lutForHdr_;
}

bool VulkanRenderer::ensureLutBaseResources() {
    if (lutSetLayout_ && lutPool_ && lutSet_ && lutUbo_ && lutUboMemory_ && lutUboMapped_ && lutFragShader_) {
        return true;
    }
    // Check optional Vulkan buffer entry points independently of Frame Warp.
    if (!vk_.vkCreateBuffer || !vk_.vkDestroyBuffer || !vk_.vkGetBufferMemoryRequirements ||
            !vk_.vkBindBufferMemory || !vk_.vkMapMemory || !vk_.vkUnmapMemory ||
            !vk_.vkCmdCopyBufferToImage) {
        ALOGW("3D LUT unavailable: Vulkan driver lacks buffer/transfer entry points");
        return false;
    }
    VkFormatProperties fmtProps {};
    vk_.vkGetPhysicalDeviceFormatProperties(physicalDevice_, VK_FORMAT_R16G16B16A16_SFLOAT, &fmtProps);
    if ((fmtProps.optimalTilingFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT) == 0) {
        ALOGW("3D LUT unavailable: R16G16B16A16_SFLOAT lacks linear filtering");
        return false;
    }

    if (!lutFragShader_) {
        VkShaderModuleCreateInfo shaderInfo {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
        size_t spvSize = 0;
        shaderInfo.pCode = warpApi_ ? warpLutFragShaderCode(&spvSize) : lutFragShaderCode(&spvSize);
        shaderInfo.codeSize = spvSize;
        if (vk_.vkCreateShaderModule(device_, &shaderInfo, nullptr, &lutFragShader_) != VK_SUCCESS) {
            ALOGE("3D LUT: vkCreateShaderModule failed");
            return false;
        }
    }

    if (!lutSampler_) {
        VkSamplerCreateInfo samplerInfo {VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
        samplerInfo.magFilter = VK_FILTER_LINEAR;
        samplerInfo.minFilter = VK_FILTER_LINEAR;
        samplerInfo.mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST;
        samplerInfo.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        samplerInfo.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        samplerInfo.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        samplerInfo.maxLod = 0.0f;
        samplerInfo.borderColor = VK_BORDER_COLOR_FLOAT_OPAQUE_BLACK;
        if (vk_.vkCreateSampler(device_, &samplerInfo, nullptr, &lutSampler_) != VK_SUCCESS) {
            ALOGE("3D LUT: vkCreateSampler failed");
            return false;
        }
    }

    if (!lutSetLayout_) {
        VkDescriptorSetLayoutBinding bindings[2] {};
        bindings[0].binding = 0;
        bindings[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
        bindings[0].descriptorCount = 1;
        bindings[0].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
        bindings[0].pImmutableSamplers = &lutSampler_;
        bindings[1].binding = 1;
        bindings[1].descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
        bindings[1].descriptorCount = 1;
        bindings[1].stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
        VkDescriptorSetLayoutCreateInfo layoutInfo {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
        layoutInfo.bindingCount = 2;
        layoutInfo.pBindings = bindings;
        if (vk_.vkCreateDescriptorSetLayout(device_, &layoutInfo, nullptr, &lutSetLayout_) != VK_SUCCESS) {
            ALOGE("3D LUT: vkCreateDescriptorSetLayout failed");
            return false;
        }
    }

    if (!lutPool_) {
        VkDescriptorPoolSize poolSizes[2] = {
            {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1},
            {VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1},
        };
        VkDescriptorPoolCreateInfo poolInfo {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
        poolInfo.maxSets = 1;
        poolInfo.poolSizeCount = 2;
        poolInfo.pPoolSizes = poolSizes;
        if (vk_.vkCreateDescriptorPool(device_, &poolInfo, nullptr, &lutPool_) != VK_SUCCESS) {
            ALOGE("3D LUT: vkCreateDescriptorPool failed");
            return false;
        }
    }

    if (!lutSet_) {
        VkDescriptorSetAllocateInfo allocInfo {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
        allocInfo.descriptorPool = lutPool_;
        allocInfo.descriptorSetCount = 1;
        allocInfo.pSetLayouts = &lutSetLayout_;
        if (vk_.vkAllocateDescriptorSets(device_, &allocInfo, &lutSet_) != VK_SUCCESS) {
            ALOGE("3D LUT: vkAllocateDescriptorSets failed");
            return false;
        }
    }

    if (!lutUbo_ || !lutUboMemory_ || !lutUboMapped_) {
        VkBuffer ubo = VK_NULL_HANDLE;
        VkDeviceMemory uboMem = VK_NULL_HANDLE;
        void* mapped = nullptr;
        const auto cleanupUbo = [&]() {
            if (mapped && uboMem) vk_.vkUnmapMemory(device_, uboMem);
            if (ubo) vk_.vkDestroyBuffer(device_, ubo, nullptr);
            if (uboMem) vk_.vkFreeMemory(device_, uboMem, nullptr);
        };
        VkBufferCreateInfo bufInfo {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
        bufInfo.size = sizeof(LutUniformParams);
        bufInfo.usage = VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT;
        bufInfo.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        if (vk_.vkCreateBuffer(device_, &bufInfo, nullptr, &ubo) != VK_SUCCESS) {
            ALOGE("3D LUT: vkCreateBuffer(UBO) failed");
            return false;
        }
        VkMemoryRequirements reqs {};
        vk_.vkGetBufferMemoryRequirements(device_, ubo, &reqs);
        const int32_t type = findMemoryType(
                reqs.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
        if (type < 0) {
            ALOGE("3D LUT: no host-coherent memory for UBO");
            cleanupUbo();
            return false;
        }
        VkMemoryAllocateInfo memInfo {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        memInfo.allocationSize = reqs.size;
        memInfo.memoryTypeIndex = static_cast<uint32_t>(type);
        if (vk_.vkAllocateMemory(device_, &memInfo, nullptr, &uboMem) != VK_SUCCESS ||
                vk_.vkBindBufferMemory(device_, ubo, uboMem, 0) != VK_SUCCESS ||
                vk_.vkMapMemory(device_, uboMem, 0, sizeof(LutUniformParams), 0, &mapped) != VK_SUCCESS ||
                mapped == nullptr) {
            ALOGE("3D LUT: UBO memory bind/map failed");
            cleanupUbo();
            return false;
        }
        lutUbo_ = ubo;
        lutUboMemory_ = uboMem;
        lutUboMapped_ = mapped;
    }

    return true;
}

bool VulkanRenderer::ensureLutPipeline() {
    if (lutPipeline_) {
        return true;
    }
    if (!haveConversion_ || !setLayout_ || !lutSetLayout_ || !lutFragShader_ || !renderPass_) {
        return false;
    }
    if (!lutPipelineLayout_) {
        VkPushConstantRange range {VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof(PushConstants)};
        VkDescriptorSetLayout setLayouts[3] {};
        uint32_t layoutCount = 0;
        setLayouts[layoutCount++] = setLayout_;
        if (warpApi_) {
            setLayouts[layoutCount++] = warpSetLayout_;
        }
        setLayouts[layoutCount++] = lutSetLayout_;
        VkPipelineLayoutCreateInfo plInfo {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
        plInfo.setLayoutCount = layoutCount;
        plInfo.pSetLayouts = setLayouts;
        plInfo.pushConstantRangeCount = 1;
        plInfo.pPushConstantRanges = &range;
        if (vk_.vkCreatePipelineLayout(device_, &plInfo, nullptr, &lutPipelineLayout_) != VK_SUCCESS) {
            ALOGE("3D LUT: vkCreatePipelineLayout failed");
            return false;
        }
    }
    return createPipeline(lutPipelineLayout_, lutFragShader_, &lutPipeline_);
}

bool VulkanRenderer::uploadLutImage(uint32_t size, const float domainMin[3], const float domainMax[3],
                                    const uint8_t* rgba16f, size_t byteLen) {
    if (!ensureLutBaseResources()) {
        return false;
    }

    // Create the new 3D image and staging upload before retiring the old image so a failure keeps
    // the previous state clean.
    VkImage newImage = VK_NULL_HANDLE;
    VkDeviceMemory newMemory = VK_NULL_HANDLE;
    VkImageView newView = VK_NULL_HANDLE;
    VkBuffer staging = VK_NULL_HANDLE;
    VkDeviceMemory stagingMemory = VK_NULL_HANDLE;
    VkCommandBuffer uploadCmd = VK_NULL_HANDLE;
    VkFence uploadFence = VK_NULL_HANDLE;

    const auto cleanupStaging = [&]() {
        if (uploadFence) vk_.vkDestroyFence(device_, uploadFence, nullptr);
        if (uploadCmd) vk_.vkFreeCommandBuffers(device_, commandPool_, 1, &uploadCmd);
        if (staging) vk_.vkDestroyBuffer(device_, staging, nullptr);
        if (stagingMemory) vk_.vkFreeMemory(device_, stagingMemory, nullptr);
    };
    const auto cleanupNewImage = [&]() {
        if (newView) vk_.vkDestroyImageView(device_, newView, nullptr);
        if (newImage) vk_.vkDestroyImage(device_, newImage, nullptr);
        if (newMemory) vk_.vkFreeMemory(device_, newMemory, nullptr);
    };

    VkImageCreateInfo imageInfo {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    imageInfo.imageType = VK_IMAGE_TYPE_3D;
    imageInfo.format = VK_FORMAT_R16G16B16A16_SFLOAT;
    imageInfo.extent = {size, size, size};
    imageInfo.mipLevels = 1;
    imageInfo.arrayLayers = 1;
    imageInfo.samples = VK_SAMPLE_COUNT_1_BIT;
    imageInfo.tiling = VK_IMAGE_TILING_OPTIMAL;
    imageInfo.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    imageInfo.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    imageInfo.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    if (vk_.vkCreateImage(device_, &imageInfo, nullptr, &newImage) != VK_SUCCESS) {
        ALOGE("3D LUT: vkCreateImage(%u^3) failed", size);
        return false;
    }
    VkMemoryRequirements imgReqs {};
    vk_.vkGetImageMemoryRequirements(device_, newImage, &imgReqs);
    int32_t imgMemType = findMemoryType(imgReqs.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (imgMemType < 0) {
        imgMemType = findMemoryType(imgReqs.memoryTypeBits, 0);
    }
    if (imgMemType < 0) {
        cleanupNewImage();
        return false;
    }
    VkMemoryAllocateInfo imgAlloc {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    imgAlloc.allocationSize = imgReqs.size;
    imgAlloc.memoryTypeIndex = static_cast<uint32_t>(imgMemType);
    if (vk_.vkAllocateMemory(device_, &imgAlloc, nullptr, &newMemory) != VK_SUCCESS ||
            vk_.vkBindImageMemory(device_, newImage, newMemory, 0) != VK_SUCCESS) {
        cleanupNewImage();
        return false;
    }
    VkImageViewCreateInfo viewInfo {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    viewInfo.image = newImage;
    viewInfo.viewType = VK_IMAGE_VIEW_TYPE_3D;
    viewInfo.format = VK_FORMAT_R16G16B16A16_SFLOAT;
    viewInfo.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    if (vk_.vkCreateImageView(device_, &viewInfo, nullptr, &newView) != VK_SUCCESS) {
        cleanupNewImage();
        return false;
    }

    // One-shot host-coherent staging buffer.
    VkBufferCreateInfo bufInfo {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    bufInfo.size = static_cast<VkDeviceSize>(byteLen);
    bufInfo.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    bufInfo.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    if (vk_.vkCreateBuffer(device_, &bufInfo, nullptr, &staging) != VK_SUCCESS) {
        cleanupStaging();
        cleanupNewImage();
        return false;
    }
    VkMemoryRequirements bufReqs {};
    vk_.vkGetBufferMemoryRequirements(device_, staging, &bufReqs);
    const int32_t stagingType = findMemoryType(
            bufReqs.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    if (stagingType < 0) {
        cleanupStaging();
        cleanupNewImage();
        return false;
    }
    VkMemoryAllocateInfo stagingAlloc {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    stagingAlloc.allocationSize = bufReqs.size;
    stagingAlloc.memoryTypeIndex = static_cast<uint32_t>(stagingType);
    void* mapped = nullptr;
    if (vk_.vkAllocateMemory(device_, &stagingAlloc, nullptr, &stagingMemory) != VK_SUCCESS ||
            vk_.vkBindBufferMemory(device_, staging, stagingMemory, 0) != VK_SUCCESS ||
            vk_.vkMapMemory(device_, stagingMemory, 0, static_cast<VkDeviceSize>(byteLen), 0, &mapped) != VK_SUCCESS) {
        cleanupStaging();
        cleanupNewImage();
        return false;
    }
    memcpy(mapped, rgba16f, byteLen);
    vk_.vkUnmapMemory(device_, stagingMemory);

    VkCommandBufferAllocateInfo cmdAlloc {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cmdAlloc.commandPool = commandPool_;
    cmdAlloc.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cmdAlloc.commandBufferCount = 1;
    VkFenceCreateInfo fenceInfo {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    if (vk_.vkAllocateCommandBuffers(device_, &cmdAlloc, &uploadCmd) != VK_SUCCESS ||
            vk_.vkCreateFence(device_, &fenceInfo, nullptr, &uploadFence) != VK_SUCCESS) {
        cleanupStaging();
        cleanupNewImage();
        return false;
    }

    VkCommandBufferBeginInfo beginInfo {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    beginInfo.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    vk_.vkBeginCommandBuffer(uploadCmd, &beginInfo);

    VkImageMemoryBarrier toDst {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
    toDst.srcAccessMask = 0;
    toDst.dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    toDst.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    toDst.newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    toDst.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    toDst.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    toDst.image = newImage;
    toDst.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    vk_.vkCmdPipelineBarrier(uploadCmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
                             0, 0, nullptr, 0, nullptr, 1, &toDst);

    VkBufferImageCopy region {};
    region.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
    region.imageExtent = {size, size, size};
    vk_.vkCmdCopyBufferToImage(uploadCmd, staging, newImage, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);

    VkImageMemoryBarrier toRead = toDst;
    toRead.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    toRead.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;
    toRead.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    toRead.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    vk_.vkCmdPipelineBarrier(uploadCmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                             0, 0, nullptr, 0, nullptr, 1, &toRead);

    if (vk_.vkEndCommandBuffer(uploadCmd) != VK_SUCCESS) {
        cleanupStaging();
        cleanupNewImage();
        return false;
    }

    VkSubmitInfo submit {VK_STRUCTURE_TYPE_SUBMIT_INFO};
    submit.commandBufferCount = 1;
    submit.pCommandBuffers = &uploadCmd;
    VkResult subRes = VK_SUCCESS;
    {
        std::lock_guard<std::mutex> lock(queueMutex_);
        subRes = vk_.vkQueueSubmit(queue_, 1, &submit, uploadFence);
    }
    if (subRes != VK_SUCCESS) {
        ALOGE("3D LUT: upload vkQueueSubmit failed (%d)", subRes);
        if (subRes == VK_ERROR_DEVICE_LOST) {
            deviceLost_ = true;
            setFatal("the GPU was lost (3D LUT upload submit)");
        }
        cleanupStaging();
        cleanupNewImage();
        return false;
    }
    const VkResult waitRes = waitFence(uploadFence, kFenceTimeoutNs);
    if (waitRes != VK_SUCCESS) {
        ALOGE("3D LUT: upload waitFence failed (%d)", waitRes);
        if (waitRes == VK_ERROR_DEVICE_LOST) {
            deviceLost_ = true;
            setFatal("the GPU was lost (3D LUT upload wait)");
        }
        // Queue submission succeeded, so the GPU may still access staging or newImage. Retain every
        // handle until its fence signals or device teardown completes cleanly.
        abandonedLutUploads_.push_back(AbandonedLutUpload {
                uploadFence, uploadCmd, staging, stagingMemory, newImage, newView, newMemory});
        return false;
    }
    cleanupStaging();
    drainAbandonedLutUploads(false);

    // Retire previous LUT image & descriptors only after all in-flight frames finish reading them.
    waitIdle();
    if (wedged_ || deviceLost_ || quit_) {
        cleanupNewImage();
        return false;
    }
    destroyLutImage();
    lutImage_ = newImage;
    lutMemory_ = newMemory;
    lutView_ = newView;

    LutUniformParams params {};
    params.domainMinSize[0] = domainMin[0];
    params.domainMinSize[1] = domainMin[1];
    params.domainMinSize[2] = domainMin[2];
    params.domainMinSize[3] = static_cast<float>(size);
    params.domainInvSpan[0] = 1.0f / (domainMax[0] - domainMin[0]);
    params.domainInvSpan[1] = 1.0f / (domainMax[1] - domainMin[1]);
    params.domainInvSpan[2] = 1.0f / (domainMax[2] - domainMin[2]);
    params.domainInvSpan[3] = 0.0f;
    memcpy(lutUboMapped_, &params, sizeof(params));

    VkDescriptorImageInfo imgDesc {};
    imgDesc.imageView = lutView_;
    imgDesc.imageLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    VkDescriptorBufferInfo uboDesc {};
    uboDesc.buffer = lutUbo_;
    uboDesc.offset = 0;
    uboDesc.range = sizeof(LutUniformParams);
    VkWriteDescriptorSet writes[2] {};
    writes[0].sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;
    writes[0].dstSet = lutSet_;
    writes[0].dstBinding = 0;
    writes[0].descriptorCount = 1;
    writes[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    writes[0].pImageInfo = &imgDesc;
    writes[1].sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;
    writes[1].dstSet = lutSet_;
    writes[1].dstBinding = 1;
    writes[1].descriptorCount = 1;
    writes[1].descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
    writes[1].pBufferInfo = &uboDesc;
    vk_.vkUpdateDescriptorSets(device_, 2, writes, 0, nullptr);
    ALOGI("3D LUT uploaded (%ux%ux%u RGBA16F)", size, size, size);
    return true;
}

bool VulkanRenderer::applyPendingLut() {
    PendingColorLut update;
    {
        std::lock_guard<std::mutex> lock(mutex_);
        if (!pendingLut_.hasUpdate) {
            return false;
        }
        update = std::move(pendingLut_);
        pendingLut_ = PendingColorLut {};
    }
    if (update.enabledOnly) {
        if (!lutUploaded_ || lutEnabled_ == update.enabled) {
            lutEnabled_ = update.enabled;
            return false;
        }
        lutEnabled_ = update.enabled;
        hdr10PlusDirty_ = true;
        colorLutActiveAtomic_.store(lutActive() && lutPipeline_ != VK_NULL_HANDLE,
                                    std::memory_order_relaxed);
        return true;
    }
    if (update.clear) {
        const bool hadLut = lutUploaded_ || lutImage_ != VK_NULL_HANDLE || lutEnabled_;
        const int resultState = update.fail ? kLutStatusFailed : kLutStatusNone;
        lutUploaded_ = false;
        lutEnabled_ = false;
        lutForHdr_ = false;
        lutRevision_ = update.revision;
        colorLutActiveAtomic_.store(false, std::memory_order_relaxed);
        if (!hadLut) {
            // Already-empty clear: zero GPU waits and zero redundant redraws.
            publishLutStatus(update.revision, resultState);
            return false;
        }
        waitIdle();
        if (!wedged_ && !deviceLost_) {
            destroyLutImage();
            drainAbandonedLutUploads(false);
        }
        hdr10PlusDirty_ = true;
        publishLutStatus(update.revision, resultState);
        return true;
    }
    // Replacement immediately clears/bypasses any previous display's LUT so a failed replacement
    // can never leave another display's calibration active.
    const bool wasActive = lutActive();
    lutUploaded_ = false;
    lutEnabled_ = false;
    lutForHdr_ = false;
    lutRevision_ = update.revision;
    colorLutActiveAtomic_.store(false, std::memory_order_relaxed);
    if (!uploadLutImage(update.size, update.domainMin, update.domainMax,
                        update.rgba16f.data(), update.rgba16f.size())) {
        if (lutImage_ != VK_NULL_HANDLE) {
            waitIdle();
            if (!wedged_ && !deviceLost_) {
                destroyLutImage();
                drainAbandonedLutUploads(false);
            }
        }
        hdr10PlusDirty_ = true;
        publishLutStatus(update.revision, kLutStatusFailed);
        return wasActive;
    }
    int status = kLutStatusUploaded;
    if (haveConversion_ && renderPass_) {
        if (!ensureLutPipeline()) {
            waitIdle();
            if (!wedged_ && !deviceLost_) {
                destroyLutImage();
            }
            hdr10PlusDirty_ = true;
            publishLutStatus(update.revision, kLutStatusFailed);
            return wasActive;
        }
        status = kLutStatusActive;
    }
    lutUploaded_ = true;
    lutForHdr_ = update.forHdr;
    lutEnabled_ = update.enabled;
    hdr10PlusDirty_ = true;
    colorLutActiveAtomic_.store(lutActive() && lutPipeline_ != VK_NULL_HANDLE,
                                std::memory_order_relaxed);
    publishLutStatus(update.revision, status);
    return true;
}

void VulkanRenderer::drainAbandonedLutUploads(bool forceDestroy) {
    auto it = abandonedLutUploads_.begin();
    while (it != abandonedLutUploads_.end()) {
        const bool done = forceDestroy ||
                          (it->fence != VK_NULL_HANDLE && vk_.vkGetFenceStatus &&
                           vk_.vkGetFenceStatus(device_, it->fence) == VK_SUCCESS);
        if (!done) {
            ++it;
            continue;
        }
        if (it->fence) vk_.vkDestroyFence(device_, it->fence, nullptr);
        if (it->cmd && commandPool_) vk_.vkFreeCommandBuffers(device_, commandPool_, 1, &it->cmd);
        if (it->staging && vk_.vkDestroyBuffer) vk_.vkDestroyBuffer(device_, it->staging, nullptr);
        if (it->stagingMemory) vk_.vkFreeMemory(device_, it->stagingMemory, nullptr);
        if (it->view) vk_.vkDestroyImageView(device_, it->view, nullptr);
        if (it->image) vk_.vkDestroyImage(device_, it->image, nullptr);
        if (it->memory) vk_.vkFreeMemory(device_, it->memory, nullptr);
        it = abandonedLutUploads_.erase(it);
    }
}

void VulkanRenderer::destroyLutImage() {
    if (lutView_) vk_.vkDestroyImageView(device_, lutView_, nullptr);
    if (lutImage_) vk_.vkDestroyImage(device_, lutImage_, nullptr);
    if (lutMemory_) vk_.vkFreeMemory(device_, lutMemory_, nullptr);
    lutView_ = VK_NULL_HANDLE;
    lutImage_ = VK_NULL_HANDLE;
    lutMemory_ = VK_NULL_HANDLE;
}

void VulkanRenderer::destroyLutResources() {
    drainAbandonedLutUploads(true);
    if (lutPipeline_) vk_.vkDestroyPipeline(device_, lutPipeline_, nullptr);
    if (lutPipelineLayout_) vk_.vkDestroyPipelineLayout(device_, lutPipelineLayout_, nullptr);
    destroyLutImage();
    if (lutUboMapped_ && lutUboMemory_) vk_.vkUnmapMemory(device_, lutUboMemory_);
    if (lutUbo_) vk_.vkDestroyBuffer(device_, lutUbo_, nullptr);
    if (lutUboMemory_) vk_.vkFreeMemory(device_, lutUboMemory_, nullptr);
    if (lutPool_) vk_.vkDestroyDescriptorPool(device_, lutPool_, nullptr);
    if (lutSetLayout_) vk_.vkDestroyDescriptorSetLayout(device_, lutSetLayout_, nullptr);
    if (lutSampler_) vk_.vkDestroySampler(device_, lutSampler_, nullptr);
    if (lutFragShader_) vk_.vkDestroyShaderModule(device_, lutFragShader_, nullptr);
    lutPipeline_ = VK_NULL_HANDLE;
    lutPipelineLayout_ = VK_NULL_HANDLE;
    lutUboMapped_ = nullptr;
    lutUbo_ = VK_NULL_HANDLE;
    lutUboMemory_ = VK_NULL_HANDLE;
    lutSet_ = VK_NULL_HANDLE;
    lutPool_ = VK_NULL_HANDLE;
    lutSetLayout_ = VK_NULL_HANDLE;
    lutSampler_ = VK_NULL_HANDLE;
    lutFragShader_ = VK_NULL_HANDLE;
    lutUploaded_ = false;
    lutEnabled_ = false;
    lutForHdr_ = false;
    colorLutActiveAtomic_.store(false, std::memory_order_relaxed);
}

}  // namespace vkr
