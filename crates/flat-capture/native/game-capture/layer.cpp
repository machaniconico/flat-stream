#define VK_NO_PROTOTYPES
#include "producer.hpp"
#include <map>
#include <type_traits>
#include <vulkan/vk_layer.h>
#include <vulkan/vulkan.h>

namespace
{
void vk(VkResult result)
{
    require(result == VK_SUCCESS);
}
Session *session()
{
    auto fn = reinterpret_cast<Session *(__cdecl *)()>(
        GetProcAddress(GetModuleHandleW(nullptr), "FlatOwnedSession"));
    return fn ? fn() : nullptr;
}
void *key(void *dispatchable)
{
    return *static_cast<void **>(dispatchable);
}
struct Instance
{
    VkInstance instance;
    PFN_vkGetInstanceProcAddr proc;
    PFN_GetPhysicalDeviceProcAddr physical;
};
struct Device
{
    Instance parent;
    VkPhysicalDevice physical;
    VkDevice device;
    PFN_vkGetDeviceProcAddr proc;
    PFN_vkSetDeviceLoaderData setData;
    Session *owner;
};
#define DEV(name) reinterpret_cast<PFN_vk##name>(d.proc(d.device, "vk" #name))
#define INS(name) reinterpret_cast<PFN_vk##name>(d.parent.proc(d.parent.instance, "vk" #name))
struct Slot
{
    VkCommandPool pool{};
    VkSemaphore ready{}, present{};
    VkImage image{};
    VkDeviceMemory memory{};
    std::shared_ptr<Shared> shared;
    void clear(Device &d)
    {
        if (pool)
            DEV(DestroyCommandPool)(d.device, pool, nullptr);
        if (ready)
            DEV(DestroySemaphore)(d.device, ready, nullptr);
        if (present)
            DEV(DestroySemaphore)(d.device, present, nullptr);
        if (image)
            DEV(DestroyImage)(d.device, image, nullptr);
        if (memory)
            DEV(FreeMemory)(d.device, memory, nullptr);
        *this = {};
    }
};
struct Chain
{
    VkSurfaceKHR surface;
    VkFormat format;
    VkExtent2D extent;
    unsigned tag;
    std::vector<VkImage> images;
    std::vector<Slot> slots;
};
std::recursive_mutex guard;
std::map<void *, Instance> instances;
std::map<void *, Device> devices;
std::map<VkQueue, uint32_t> queues;
std::map<std::pair<VkDevice, VkSwapchainKHR>, Chain> chains;
template <class T> T *find(const void *head, VkStructureType type, VkLayerFunction func)
{
    for (auto p = (T *)head; p; p = (T *)p->pNext)
        if (p->sType == type && p->function == func)
            return p;
    return nullptr;
}
VkResult VKAPI_CALL createInstance(const VkInstanceCreateInfo *ci, const VkAllocationCallbacks *a,
                                   VkInstance *out)
{
    auto l = find<VkLayerInstanceCreateInfo>(ci->pNext, VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
                                             VK_LAYER_LINK_INFO);
    if (!l || !l->u.pLayerInfo)
        return VK_ERROR_INITIALIZATION_FAILED;
    auto link = l->u.pLayerInfo;
    l->u.pLayerInfo = link->pNext;
    auto proc = link->pfnNextGetInstanceProcAddr;
    auto fn = reinterpret_cast<PFN_vkCreateInstance>(proc(nullptr, "vkCreateInstance"));
    auto result = fn(ci, a, out);
    if (result == VK_SUCCESS)
    {
        std::lock_guard lock(guard);
        instances[key(*out)] = {*out, proc, link->pfnNextGetPhysicalDeviceProcAddr};
    }
    return result;
}
void VKAPI_CALL destroyInstance(VkInstance inst, const VkAllocationCallbacks *a)
{
    if (!inst)
        return;
    std::unique_lock lock(guard);
    auto i = instances.at(key(inst));
    instances.erase(key(inst));
    lock.unlock();
    reinterpret_cast<PFN_vkDestroyInstance>(i.proc(inst, "vkDestroyInstance"))(inst, a);
}
bool supported(Device &d, const VkDeviceCreateInfo &ci)
{
    auto has = [&](const char *name) {
        for (UINT i = 0; i < ci.enabledExtensionCount; i++)
            if (!strcmp(ci.ppEnabledExtensionNames[i], name))
                return true;
        return false;
    };
    if (!d.owner || !d.setData || !has("VK_KHR_external_memory_win32") ||
        !has("VK_KHR_external_semaphore_win32") || !has("VK_KHR_swapchain"))
        return false;
    bool timeline = false;
    for (auto p = static_cast<const VkBaseInStructure *>(ci.pNext); p; p = p->pNext)
    {
        if (p->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES)
            timeline =
                reinterpret_cast<const VkPhysicalDeviceTimelineSemaphoreFeatures *>(p)->timelineSemaphore;
        if (p->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES)
            timeline = reinterpret_cast<const VkPhysicalDeviceVulkan12Features *>(p)->timelineSemaphore;
    }
    if (!timeline || ci.queueCreateInfoCount != 1 || ci.pQueueCreateInfos->flags)
        return false;
    VkPhysicalDeviceIDProperties id{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
    VkPhysicalDeviceProperties2 props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &id};
    INS(GetPhysicalDeviceProperties2)(d.physical, &props);
    if (!id.deviceLUIDValid || id.deviceNodeMask != 1 || memcmp(id.deviceLUID, &d.owner->gpu.id, 8))
        return false;
    VkSemaphoreTypeCreateInfo type{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, nullptr,
                                   VK_SEMAPHORE_TYPE_TIMELINE, 0};
    VkPhysicalDeviceExternalSemaphoreInfo query{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,
                                                &type, VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT};
    VkExternalSemaphoreProperties sem{VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES};
    INS(GetPhysicalDeviceExternalSemaphoreProperties)(d.physical, &query, &sem);
    return (sem.externalSemaphoreFeatures & VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT) != 0;
}
VkResult VKAPI_CALL createDevice(VkPhysicalDevice physical, const VkDeviceCreateInfo *ci,
                                 const VkAllocationCallbacks *a, VkDevice *out)
{
    std::unique_lock lock(guard);
    auto i = instances.at(key(physical));
    lock.unlock();
    auto l = find<VkLayerDeviceCreateInfo>(ci->pNext, VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
                                           VK_LAYER_LINK_INFO);
    auto data = find<VkLayerDeviceCreateInfo>(ci->pNext, VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
                                              VK_LOADER_DATA_CALLBACK);
    if (!l || !l->u.pLayerInfo)
        return VK_ERROR_INITIALIZATION_FAILED;
    auto link = l->u.pLayerInfo;
    auto proc = link->pfnNextGetDeviceProcAddr;
    auto create =
        reinterpret_cast<PFN_vkCreateDevice>(link->pfnNextGetInstanceProcAddr(i.instance, "vkCreateDevice"));
    l->u.pLayerInfo = link->pNext;
    auto result = create(physical, ci, a, out);
    if (result == VK_SUCCESS)
    {
        Device d{i, physical, *out, proc, data ? data->u.pfnSetDeviceLoaderData : nullptr, session()};
        if (!supported(d, *ci))
            d.owner = nullptr;
        lock.lock();
        devices[key(*out)] = d;
    }
    return result;
}
void VKAPI_CALL destroyDevice(VkDevice device, const VkAllocationCallbacks *a)
{
    if (!device)
        return;
    std::unique_lock lock(guard);
    auto d = devices.at(key(device));
    std::erase_if(queues, [&](const auto &entry) { return key(entry.first) == key(device); });
    devices.erase(key(device));
    lock.unlock();
    DEV(DestroyDevice)(device, a);
}
void VKAPI_CALL getQueue(VkDevice device, uint32_t family, uint32_t index, VkQueue *out)
{
    std::lock_guard lock(guard);
    auto &d = devices.at(key(device));
    DEV(GetDeviceQueue)(device, family, index, out);
    if (d.owner && *out)
        queues[*out] = family;
}
unsigned formatTag(VkFormat f, VkColorSpaceKHR c)
{
    if (c == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR)
    {
        if (f == VK_FORMAT_R8G8B8A8_UNORM || f == VK_FORMAT_R8G8B8A8_SRGB)
            return 1;
        if (f == VK_FORMAT_B8G8R8A8_UNORM || f == VK_FORMAT_B8G8R8A8_SRGB)
            return 2;
    }
    if (c == VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT && f == VK_FORMAT_R16G16B16A16_SFLOAT)
        return 3;
    if (c == VK_COLOR_SPACE_HDR10_ST2084_EXT && f == VK_FORMAT_A2B10G10R10_UNORM_PACK32)
        return 4;
    return 0;
}
VkResult VKAPI_CALL createSwap(VkDevice device, const VkSwapchainCreateInfoKHR *ci,
                               const VkAllocationCallbacks *a, VkSwapchainKHR *out)
{
    std::unique_lock lock(guard);
    auto d = devices.at(key(device));
    lock.unlock();
    auto result = DEV(CreateSwapchainKHR)(device, ci, a, out);
    unsigned tag = formatTag(ci->imageFormat, ci->imageColorSpace);
    if (result != VK_SUCCESS || !d.owner || !tag || ci->flags || ci->imageArrayLayers != 1 ||
        ci->imageSharingMode != VK_SHARING_MODE_EXCLUSIVE ||
        !(ci->imageUsage & VK_IMAGE_USAGE_TRANSFER_SRC_BIT) ||
        ci->compositeAlpha != VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR)
        return result;
    try
    {
        Chain c{ci->surface, ci->imageFormat, ci->imageExtent, tag};
        uint32_t n;
        vk(DEV(GetSwapchainImagesKHR)(device, *out, &n, nullptr));
        c.images.resize(n);
        c.slots.resize(n);
        vk(DEV(GetSwapchainImagesKHR)(device, *out, &n, c.images.data()));
        lock.lock();
        chains[{device, *out}] = std::move(c);
    }
    catch (...)
    {
    }
    return result;
}
void VKAPI_CALL destroySwap(VkDevice device, VkSwapchainKHR chain, const VkAllocationCallbacks *a)
{
    std::unique_lock lock(guard);
    auto d = devices.at(key(device));
    auto entry = chains.extract({device, chain});
    lock.unlock();
    if (!entry.empty())
        for (auto &slot : entry.mapped().slots)
            slot.clear(d);
    DEV(DestroySwapchainKHR)(device, chain, a);
}
constexpr auto external = VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D12_RESOURCE_BIT;
void prepare(Device &d, Chain &c, Slot &slot, uint32_t family)
{
    VkBool32 present = false;
    vk(INS(GetPhysicalDeviceSurfaceSupportKHR)(d.physical, family, c.surface, &present));
    uint32_t count;
    INS(GetPhysicalDeviceQueueFamilyProperties)(d.physical, &count, nullptr);
    std::vector<VkQueueFamilyProperties> props(count);
    INS(GetPhysicalDeviceQueueFamilyProperties)(d.physical, &count, props.data());
    require(present && family < count && (props[family].queueFlags & VK_QUEUE_GRAPHICS_BIT));
    VkPhysicalDeviceExternalImageFormatInfo ext{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
                                                nullptr, external};
    VkPhysicalDeviceImageFormatInfo2 query{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
                                           &ext,
                                           c.format,
                                           VK_IMAGE_TYPE_2D,
                                           VK_IMAGE_TILING_OPTIMAL,
                                           VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                                           0};
    VkExternalImageFormatProperties properties{VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 info{VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, &properties};
    vk(INS(GetPhysicalDeviceImageFormatProperties2)(d.physical, &query, &info));
    require(properties.externalMemoryProperties.externalMemoryFeatures &
            VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT);
    auto w = c.extent.width, h = c.extent.height;
    require(w && h && std::max(w, h) <= 7680 && std::min(w, h) <= 4320);
    slot.shared = std::make_shared<Shared>(d.owner->gpu, w, h, c.tag);
    VkExternalMemoryImageCreateInfo externalImage{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                                                  nullptr, external};
    VkImageCreateInfo image{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                            &externalImage,
                            0,
                            VK_IMAGE_TYPE_2D,
                            c.format,
                            {w, h, 1},
                            1,
                            1,
                            VK_SAMPLE_COUNT_1_BIT,
                            VK_IMAGE_TILING_OPTIMAL,
                            VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                            VK_SHARING_MODE_EXCLUSIVE};
    vk(DEV(CreateImage)(d.device, &image, nullptr, &slot.image));
    VkMemoryRequirements req;
    DEV(GetImageMemoryRequirements)(d.device, slot.image, &req);
    VkMemoryWin32HandlePropertiesKHR win{VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR};
    auto handle = slot.shared->resourceHandle.h;
    vk(DEV(GetMemoryWin32HandlePropertiesKHR)(d.device, external, handle, &win));
    uint32_t type = 0;
    while (type < 32 && !(req.memoryTypeBits & win.memoryTypeBits & (1u << type)))
        ++type;
    require(type < 32);
    VkMemoryDedicatedAllocateInfo dedicated{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, nullptr,
                                            slot.image};
    VkImportMemoryWin32HandleInfoKHR importInfo{VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR,
                                                &dedicated, external, handle};
    VkMemoryAllocateInfo alloc{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, &importInfo, req.size, type};
    vk(DEV(AllocateMemory)(d.device, &alloc, nullptr, &slot.memory));
    vk(DEV(BindImageMemory)(d.device, slot.image, slot.memory, 0));
    VkSemaphoreCreateInfo semaphore{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    vk(DEV(CreateSemaphore)(d.device, &semaphore, nullptr, &slot.present));
    VkSemaphoreTypeCreateInfo timeline{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, nullptr,
                                       VK_SEMAPHORE_TYPE_TIMELINE, 0};
    semaphore.pNext = &timeline;
    vk(DEV(CreateSemaphore)(d.device, &semaphore, nullptr, &slot.ready));
    VkImportSemaphoreWin32HandleInfoKHR imp{VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR,
                                            nullptr,
                                            slot.ready,
                                            0,
                                            VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT,
                                            slot.shared->fenceHandle.h};
    vk(DEV(ImportSemaphoreWin32HandleKHR)(d.device, &imp));
    VkCommandPoolCreateInfo pool{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, nullptr, 0, family};
    vk(DEV(CreateCommandPool)(d.device, &pool, nullptr, &slot.pool));
}
template <typename Fn, typename... Args>
void recordTransfer(PresentTrace &trace, Fn fn, Args... args)
{
    static_assert(std::is_same_v<Fn, PFN_vkCmdCopyImage> || std::is_same_v<Fn, PFN_vkCmdBlitImage>);
    fn(args...);
    if constexpr (std::is_same_v<Fn, PFN_vkCmdBlitImage>)
        ++trace.blits;
    else
        ++trace.copies;
}
VkResult copy(Device &d, VkQueue q, uint32_t family, Chain &c, Slot &slot, const VkPresentInfoKHR &p)
{
    prepare(d, c, slot, family);
    VkCommandBuffer cmd;
    VkCommandBufferAllocateInfo ai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, nullptr, slot.pool,
                                   VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
    vk(DEV(AllocateCommandBuffers)(d.device, &ai, &cmd));
    vk(d.setData(d.device, cmd));
    VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, nullptr,
                                VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
    vk(DEV(BeginCommandBuffer)(cmd, &bi));
    auto src = c.images[*p.pImageIndices];
    VkImageSubresourceRange range{VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    const auto ignored = VK_QUEUE_FAMILY_IGNORED, foreign = VK_QUEUE_FAMILY_EXTERNAL;
    VkImageMemoryBarrier before[] = {
        {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, nullptr, 0, VK_ACCESS_TRANSFER_READ_BIT,
         VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, ignored, ignored, src, range},
        {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, nullptr, 0, VK_ACCESS_TRANSFER_WRITE_BIT,
         VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, foreign, family, slot.image,
         range}};
    DEV(CmdPipelineBarrier)(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0,
                            nullptr, 0, nullptr, 2, before);
    VkImageSubresourceLayers layers{VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
    VkImageCopy region{layers, {}, layers, {}, {c.extent.width, c.extent.height, 1}};
    recordTransfer(d.owner->trace, DEV(CmdCopyImage), cmd, src, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, slot.image,
                   VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
    VkImageMemoryBarrier after[] = {
        {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, nullptr, VK_ACCESS_TRANSFER_READ_BIT, 0,
         VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, ignored, ignored, src, range},
        {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, nullptr, VK_ACCESS_TRANSFER_WRITE_BIT, 0,
         VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_GENERAL, family, foreign, slot.image, range}};
    DEV(CmdPipelineBarrier)(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0,
                            nullptr, 0, nullptr, 2, after);
    vk(DEV(EndCommandBuffer)(cmd));
    std::vector<VkPipelineStageFlags> stages(p.waitSemaphoreCount, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
    std::vector<uint64_t> waits(p.waitSemaphoreCount);
    uint64_t values[] = {d.owner->next, 0};
    VkSemaphore signals[] = {slot.ready, slot.present};
    VkTimelineSemaphoreSubmitInfo timeline{VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
                                           nullptr,
                                           p.waitSemaphoreCount,
                                           waits.data(),
                                           2,
                                           values};
    VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO,
                        &timeline,
                        p.waitSemaphoreCount,
                        p.pWaitSemaphores,
                        stages.data(),
                        1,
                        &cmd,
                        2,
                        signals};
    auto result = DEV(QueueSubmit)(q, 1, &submit, VK_NULL_HANDLE);
    if (result == VK_SUCCESS)
        d.owner->trace.submitWaits += d.owner->trace.matchingWaits(
            submit.waitSemaphoreCount, submit.pWaitSemaphores);
    return result;
}
VkResult VKAPI_CALL present(VkQueue queue, const VkPresentInfoKHR *p)
{
    std::unique_lock lock(guard);
    auto d = devices.at(key(queue));
    auto s = d.owner;
    VkPresentInfoKHR forwarded = *p;
    VkSemaphore wait{};
    if (s && s->freeSlot() && p->swapchainCount == 1 && queues.contains(queue))
    {
        auto it = chains.find({d.device, *p->pSwapchains});
        if (it != chains.end() && *p->pImageIndices < it->second.slots.size())
        {
            auto &c = it->second;
            auto &slot = c.slots[*p->pImageIndices];
            // Reacquisition of this image retires the previous presentation wait.
            s->beginCopy();
            slot.clear(d);
            try
            {
                auto result = copy(d, queue, queues.at(queue), c, slot, *p);
                if (result == VK_SUCCESS)
                {
                    wait = slot.present;
                    forwarded.pWaitSemaphores = &wait;
                    forwarded.waitSemaphoreCount = 1;
                    s->submit(slot.shared->descriptor(s->next, true), slot.shared);
                }
                else if (result == VK_ERROR_DEVICE_LOST)
                    s->ended = true;
            }
            catch (...)
            {
                if (wait)
                    s->ended = true;
            }
        }
    }
    lock.unlock();
    auto next = DEV(QueuePresentKHR);
    auto result = s ? s->trace.dispatch(next, queue, wait ? &forwarded : p, wait)
                    : next(queue, p);
    if (s && result == VK_ERROR_DEVICE_LOST)
        s->ended = true;
    return result;
}
#define ENTRY(symbol, fn)                                                                                    \
    if (!strcmp(name, "vk" #symbol))                                                                         \
    return reinterpret_cast<PFN_vkVoidFunction>(fn)
PFN_vkVoidFunction intercept(const char *name)
{
    ENTRY(DestroyDevice, destroyDevice);
    ENTRY(GetDeviceQueue, getQueue);
    ENTRY(CreateSwapchainKHR, createSwap);
    ENTRY(DestroySwapchainKHR, destroySwap);
    ENTRY(QueuePresentKHR, present);
    return nullptr;
}
PFN_vkVoidFunction VKAPI_CALL gdpa(VkDevice dev, const char *name)
{
    ENTRY(GetDeviceProcAddr, gdpa);
    std::lock_guard lock(guard);
    auto &d = devices.at(key(dev));
    auto next = d.proc(dev, name);
    if (next)
        if (auto fn = intercept(name))
            return fn;
    return next;
}
PFN_vkVoidFunction VKAPI_CALL gipa(VkInstance inst, const char *name)
{
    ENTRY(GetInstanceProcAddr, gipa);
    ENTRY(CreateInstance, createInstance);
    if (!inst)
        return nullptr;
    ENTRY(GetDeviceProcAddr, gdpa);
    ENTRY(CreateDevice, createDevice);
    ENTRY(DestroyInstance, destroyInstance);
    if (auto fn = intercept(name))
        return fn;
    std::lock_guard lock(guard);
    return instances.at(key(inst)).proc(inst, name);
}
PFN_vkVoidFunction VKAPI_CALL physicalProc(VkInstance inst, const char *name)
{
    std::lock_guard lock(guard);
    auto i = instances.at(key(inst));
    return i.physical ? i.physical(inst, name) : nullptr;
}
} // namespace
#ifdef _M_IX86
#pragma comment(                                                                                             \
    linker,                                                                                                  \
    "/export:FlatStreamNegotiateLoaderLayerInterfaceVersion=_FlatStreamNegotiateLoaderLayerInterfaceVersion@4")
#endif
extern "C" __declspec(dllexport) VkResult VKAPI_CALL
FlatStreamNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *v)
{
    if (!v || v->sType != LAYER_NEGOTIATE_INTERFACE_STRUCT || v->loaderLayerInterfaceVersion < 2)
        return VK_ERROR_INITIALIZATION_FAILED;
    v->loaderLayerInterfaceVersion = 2;
    v->pfnGetInstanceProcAddr = gipa;
    v->pfnGetDeviceProcAddr = gdpa;
    v->pfnGetPhysicalDeviceProcAddr = physicalProc;
    if (auto s = session())
        ++s->negotiations;
    return VK_SUCCESS;
}
