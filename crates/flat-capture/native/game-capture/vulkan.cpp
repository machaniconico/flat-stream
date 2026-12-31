#include "producer.hpp"
namespace
{
void vk(VkResult r)
{
    require(r == VK_SUCCESS);
}
std::atomic_uint errors = 0;
VKAPI_ATTR VkBool32 VKAPI_CALL diagnostic(VkDebugUtilsMessageSeverityFlagBitsEXT severity,
                                          VkDebugUtilsMessageTypeFlagsEXT,
                                          const VkDebugUtilsMessengerCallbackDataEXT *, void *)
{
    if (severity & VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT)
        ++errors;
    return VK_FALSE;
}
struct Renderer
{
    VkInstance instance{};
    VkDebugUtilsMessengerEXT debug{};
    VkPhysicalDevice physical{};
    uint32_t family = UINT32_MAX;
    VkDevice device{};
    VkQueue queue{};
    VkCommandPool pool{};
    VkPhysicalDeviceMemoryProperties memory{};
    uint32_t version = 0;
    explicit Renderer(Session &s)
    {
        // Rust canonicalizes the fixture directory with a verbatim prefix.
        // The Windows loader fails to enumerate manifests with that spelling.
        constexpr auto pathVar = L"VK_IMPLICIT_LAYER_PATH";
        if (DWORD size = GetEnvironmentVariableW(pathVar, nullptr, 0))
        {
            std::wstring path(size, L'\0');
            require(GetEnvironmentVariableW(pathVar, path.data(), size) == size - 1);
            if (path.starts_with(L"\\\\?\\") && size > 7 && path[5] == L':' && path[6] == L'\\')
                require(SetEnvironmentVariableW(pathVar, path.c_str() + 4));
        }
        vk(vkEnumerateInstanceVersion(&version));
        require(version >= VK_MAKE_VERSION(1, 3, 295));
        VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO,
                              nullptr,
                              "Flat Stream fixture",
                              1,
                              nullptr,
                              0,
                              VK_API_VERSION_1_3};
        const char *extensions[] = {"VK_KHR_surface", "VK_KHR_win32_surface", "VK_EXT_swapchain_colorspace",
                                    "VK_EXT_debug_utils", "VK_EXT_validation_features"};
        const char *validation = "VK_LAYER_KHRONOS_validation";
        VkValidationFeatureEnableEXT sync = VK_VALIDATION_FEATURE_ENABLE_SYNCHRONIZATION_VALIDATION_EXT;
        VkValidationFeaturesEXT features{VK_STRUCTURE_TYPE_VALIDATION_FEATURES_EXT, nullptr, 1, &sync};
        VkInstanceCreateInfo ci{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                s.validation ? &features : nullptr,
                                0,
                                &app,
                                s.validation ? 1u : 0u,
                                &validation,
                                s.validation ? 5u : 3u,
                                extensions};
        vk(vkCreateInstance(&ci, nullptr, &instance));
        if (s.validation)
        {
            VkDebugUtilsMessengerCreateInfoEXT msg{VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT,
                                                   nullptr,
                                                   0,
                                                   VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT,
                                                   VK_DEBUG_UTILS_MESSAGE_TYPE_GENERAL_BIT_EXT |
                                                       VK_DEBUG_UTILS_MESSAGE_TYPE_VALIDATION_BIT_EXT |
                                                       VK_DEBUG_UTILS_MESSAGE_TYPE_PERFORMANCE_BIT_EXT,
                                                   diagnostic};
            auto create = reinterpret_cast<PFN_vkCreateDebugUtilsMessengerEXT>(
                vkGetInstanceProcAddr(instance, "vkCreateDebugUtilsMessengerEXT"));
            require(create);
            vk(create(instance, &msg, nullptr, &debug));
        }
        uint32_t count = 0;
        vk(vkEnumeratePhysicalDevices(instance, &count, nullptr));
        std::vector<VkPhysicalDevice> all(count);
        vk(vkEnumeratePhysicalDevices(instance, &count, all.data()));
        for (auto pd : all)
        {
            VkPhysicalDeviceIDProperties id{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
            VkPhysicalDeviceProperties2 props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &id};
            vkGetPhysicalDeviceProperties2(pd, &props);
            if (id.deviceLUIDValid && !memcmp(&s.gpu.id, id.deviceLUID, 8))
            {
                physical = pd;
                break;
            }
        }
        require(physical);
        vkGetPhysicalDeviceMemoryProperties(physical, &memory);
        vkGetPhysicalDeviceQueueFamilyProperties(physical, &count, nullptr);
        std::vector<VkQueueFamilyProperties> q(count);
        vkGetPhysicalDeviceQueueFamilyProperties(physical, &count, q.data());
        for (UINT i = 0; i < count; i++)
            if ((q[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) &&
                vkGetPhysicalDeviceWin32PresentationSupportKHR(physical, i))
            {
                family = i;
                break;
            }
        require(family != UINT32_MAX);
        float priority = 1;
        VkDeviceQueueCreateInfo queueInfo{
            VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, nullptr, 0, family, 1, &priority};
        const char *deviceExt[] = {"VK_KHR_swapchain", "VK_KHR_external_memory_win32",
                                   "VK_KHR_external_semaphore_win32"};
        VkPhysicalDeviceTimelineSemaphoreFeatures timeline{
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES, nullptr, VK_TRUE};
        VkDeviceCreateInfo dc{
            VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, &timeline, 0, 1, &queueInfo, 0, nullptr, 3, deviceExt};
        vk(vkCreateDevice(physical, &dc, nullptr, &device));
        vkGetDeviceQueue(device, family, 0, &queue);
        VkCommandPoolCreateInfo poolInfo{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, nullptr, 0, family};
        vk(vkCreateCommandPool(device, &poolInfo, nullptr, &pool));
    }
    ~Renderer()
    {
        vkDestroyCommandPool(device, pool, nullptr);
        vkDestroyDevice(device, nullptr);
        if (debug)
            reinterpret_cast<PFN_vkDestroyDebugUtilsMessengerEXT>(
                vkGetInstanceProcAddr(instance, "vkDestroyDebugUtilsMessengerEXT"))(instance, debug, nullptr);
        vkDestroyInstance(instance, nullptr);
    }
};
struct Surface
{
    Renderer &r;
    HWND hwnd;
    VkSurfaceKHR surface;
    VkSwapchainKHR chain;
    VkSemaphore acquired;
    VkBuffer upload{};
    VkDeviceMemory memory{};
    uint32_t index = 0;
    unsigned tag = 0;
    std::vector<VkImage> images;
    Surface(Renderer &renderer, bool hdr, bool transfer) : r(renderer), hwnd(window(6, 2))
    {
        VkWin32SurfaceCreateInfoKHR wc{VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR, nullptr, 0,
                                       GetModuleHandleW(nullptr), hwnd};
        vk(vkCreateWin32SurfaceKHR(r.instance, &wc, nullptr, &surface));
        VkBool32 available;
        vk(vkGetPhysicalDeviceSurfaceSupportKHR(r.physical, r.family, surface, &available));
        require(available);
        VkSurfaceCapabilitiesKHR caps;
        vk(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(r.physical, surface, &caps));
        uint32_t count;
        vk(vkGetPhysicalDeviceSurfaceFormatsKHR(r.physical, surface, &count, nullptr));
        std::vector<VkSurfaceFormatKHR> formats(count);
        vk(vkGetPhysicalDeviceSurfaceFormatsKHR(r.physical, surface, &count, formats.data()));
        VkSurfaceFormatKHR choice{};
        for (auto f : formats)
        {
            unsigned t = 0;
            if (hdr)
            {
                if (f.format == VK_FORMAT_R16G16B16A16_SFLOAT &&
                    f.colorSpace == VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT)
                    t = 3;
                if (f.format == VK_FORMAT_A2B10G10R10_UNORM_PACK32 &&
                    f.colorSpace == VK_COLOR_SPACE_HDR10_ST2084_EXT)
                    t = 4;
            }
            else if (f.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR)
            {
                if (f.format == VK_FORMAT_R8G8B8A8_UNORM)
                    t = 1;
                if (f.format == VK_FORMAT_B8G8R8A8_UNORM)
                    t = 2;
            }
            if (t)
            {
                tag = t;
                choice = f;
                break;
            }
        }
        require(tag != 0);
        VkImageUsageFlags usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
        if (transfer)
            usage |= VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        require((caps.supportedUsageFlags & usage) == usage);
        VkSwapchainCreateInfoKHR ci{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                                    nullptr,
                                    0,
                                    surface,
                                    caps.minImageCount,
                                    choice.format,
                                    choice.colorSpace,
                                    {6, 2},
                                    1,
                                    usage,
                                    VK_SHARING_MODE_EXCLUSIVE,
                                    0,
                                    nullptr,
                                    caps.currentTransform,
                                    VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
                                    VK_PRESENT_MODE_FIFO_KHR,
                                    VK_TRUE};
        vk(vkCreateSwapchainKHR(r.device, &ci, nullptr, &chain));
        vk(vkGetSwapchainImagesKHR(r.device, chain, &count, nullptr));
        images.resize(count);
        vk(vkGetSwapchainImagesKHR(r.device, chain, &count, images.data()));
        VkSemaphoreCreateInfo si{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
        vk(vkCreateSemaphore(r.device, &si, nullptr, &acquired));
    }
    void render(VkCommandBuffer cmd)
    {
        vk(vkAcquireNextImageKHR(r.device, chain, 1000000000, acquired, VK_NULL_HANDLE, &index));
        VkBufferCreateInfo buf{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                               nullptr,
                               0,
                               12 * bpp(tag),
                               VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                               VK_SHARING_MODE_EXCLUSIVE};
        vk(vkCreateBuffer(r.device, &buf, nullptr, &upload));
        VkMemoryRequirements req;
        vkGetBufferMemoryRequirements(r.device, upload, &req);
        uint32_t i = 0;
        const auto flags = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        while (i < r.memory.memoryTypeCount && (!(req.memoryTypeBits & (1u << i)) ||
                                                (r.memory.memoryTypes[i].propertyFlags & flags) != flags))
            ++i;
        require(i < r.memory.memoryTypeCount);
        VkMemoryAllocateInfo alloc{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, nullptr, req.size, i};
        vk(vkAllocateMemory(r.device, &alloc, nullptr, &memory));
        vk(vkBindBufferMemory(r.device, upload, memory, 0));
        void *p;
        vk(vkMapMemory(r.device, memory, 0, req.size, 0, &p));
        pattern(p, 6, 2, 6 * bpp(tag), tag);
        vkUnmapMemory(r.device, memory);
        auto img = images[index];
        VkImageMemoryBarrier b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                               nullptr,
                               0,
                               VK_ACCESS_TRANSFER_WRITE_BIT,
                               VK_IMAGE_LAYOUT_UNDEFINED,
                               VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                               VK_QUEUE_FAMILY_IGNORED,
                               VK_QUEUE_FAMILY_IGNORED,
                               img,
                               {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0,
                             nullptr, 0, nullptr, 1, &b);
        VkBufferImageCopy region{0, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {}, {6, 2, 1}};
        vkCmdCopyBufferToImage(cmd, upload, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
        b.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
        b.dstAccessMask = 0;
        b.oldLayout = b.newLayout;
        b.newLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0,
                             nullptr, 0, nullptr, 1, &b);
    }
    ~Surface()
    {
        if (upload)
            vkDestroyBuffer(r.device, upload, nullptr);
        if (memory)
            vkFreeMemory(r.device, memory, nullptr);
        vkDestroySemaphore(r.device, acquired, nullptr);
        vkDestroySwapchainKHR(r.device, chain, nullptr);
        vkDestroySurfaceKHR(r.instance, surface, nullptr);
        DestroyWindow(hwnd);
    }
};
void draw(Session &s, Renderer &r, const char *name, std::vector<Surface *> targets)
{
    VkCommandBuffer cmd;
    VkCommandBufferAllocateInfo ai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, nullptr, r.pool,
                                   VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
    vk(vkAllocateCommandBuffers(r.device, &ai, &cmd));
    VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    vk(vkBeginCommandBuffer(cmd, &bi));
    std::vector<VkSwapchainKHR> chains;
    std::vector<uint32_t> indices;
    std::vector<VkSemaphore> waits;
    for (auto surface : targets)
    {
        surface->render(cmd);
        chains.push_back(surface->chain);
        indices.push_back(surface->index);
        waits.push_back(surface->acquired);
    }
    vk(vkEndCommandBuffer(cmd));
    VkSemaphore done;
    VkSemaphoreCreateInfo si{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    vk(vkCreateSemaphore(r.device, &si, nullptr, &done));
    std::vector<VkPipelineStageFlags> stages(waits.size(), VK_PIPELINE_STAGE_TRANSFER_BIT);
    VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO,
                        nullptr,
                        UINT(waits.size()),
                        waits.data(),
                        stages.data(),
                        1,
                        &cmd,
                        1,
                        &done};
    vk(vkQueueSubmit(r.queue, 1, &submit, VK_NULL_HANDLE));
    std::vector<VkResult> results(chains.size(), VK_INCOMPLETE);
    VkPresentInfoKHR info{VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                          nullptr,
                          1,
                          &done,
                          UINT(chains.size()),
                          chains.data(),
                          indices.data(),
                          results.data()};
    auto &trace = s.trace;
    trace = {};
    trace.original = info;
    trace.queue = r.queue;
    trace.wait = done;
    // Without the implicit layer the producer calls the loader directly.
    auto result = s.negotiations ? vkQueuePresentKHR(r.queue, &info)
                                 : trace.dispatch(vkQueuePresentKHR, r.queue, &info, VK_NULL_HANDLE);
    vk(result);
    vk(vkQueueWaitIdle(r.queue));
    for (auto v : results)
        vk(v);
    bool copied = trace.copies != 0;
    require(copied == s.worker.valid());
    std::ostringstream fields;
    fields << ",\"case\":\"" << name << "\",\"originalWaitConsumptions\":"
           << trace.submitWaits + trace.presentWaits << ",\"copyUsed\":" << std::boolalpha << copied
           << ",\"blitUsed\":" << (trace.blits != 0)
           << ",\"originalWaitPassedToPresent\":" << (trace.presentWaits != 0);
    s.report(fields.str(), result, copied);
    vkDestroySemaphore(r.device, done, nullptr);
    vkFreeCommandBuffers(r.device, r.pool, 1, &cmd);
}
} // namespace
void vulkanFixture(Session &s)
{
    {
        Renderer r(s);
        Surface sdr(r, false, true), hdr(r, true, true);
        std::ostringstream fields;
        fields << ",\"hdrFormat\":\"" << (hdr.tag == 3 ? "scrgb" : "hdr10")
               << "\",\"registryWrites\":0,\"loaderVersion\":[" << VK_API_VERSION_MAJOR(r.version) << ","
               << VK_API_VERSION_MINOR(r.version) << "," << VK_API_VERSION_PATCH(r.version)
               << "],\"explicitLayers\":[" << (s.validation ? "\"VK_LAYER_KHRONOS_validation\"" : "")
               << "],\"implicitLayers\":[" << (s.negotiations ? "\"VK_LAYER_FLAT_STREAM_capture\"" : "")
               << "],\"captureNegotiations\":" << s.negotiations << ",\"validationActive\":" << std::boolalpha
               << bool(r.debug);
        s.start(fields.str());
        draw(s, r, "sdr", {&sdr});
        draw(s, r, "hdr", {&hdr});
        Surface a(r, false, true), b(r, false, true), noSrc(r, false, false);
        draw(s, r, "multiple-swapchains", {&a, &b});
        draw(s, r, "no-transfer-src", {&noSrc});
    }
    std::cout << "{\"event\":\"ended\",\"registryWrites\":0,\"validationSyncErrors\":" << errors
              << ",\"validationLayoutErrors\":" << errors << "}" << std::endl;
}
