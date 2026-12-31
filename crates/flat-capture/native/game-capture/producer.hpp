#pragma once
#include "common.hpp"
#define VK_USE_PLATFORM_WIN32_KHR
#include <vulkan/vulkan.h>
#include <iostream>
#include <sstream>
inline HWND window(UINT w, UINT h)
{
    HWND hwnd = CreateWindowExW(0, L"STATIC", L"", WS_POPUP | WS_VISIBLE, 0, 0, w, h, nullptr, nullptr,
                                GetModuleHandleW(nullptr), nullptr);
    require(hwnd);
    return hwnd;
}
inline void pattern(void *address, UINT w, UINT h, UINT pitch, unsigned tag)
{
    constexpr uint16_t half[] = {0, 0x3c00, 0x4113, 0x4a40, 0x5240, 0x57d0};
    constexpr unsigned pq[] = {0, 497, 594, 769, 923, 1023};
    for (UINT y = 0; y < h; y++)
        for (UINT x = 0; x < w; x++)
        {
            auto px = static_cast<uint8_t *>(address) + y * pitch + x * bpp(tag);
            if (tag == 3)
            {
                auto a = half[x % 6];
                uint16_t rgba[] = {a, a, a, 0x3800};
                memcpy(px, rgba, 8);
            }
            else if (tag == 4)
            {
                auto n = pq[x % 6];
                unsigned word = n | (n << 10) | (n << 20) | (1u << 30);
                memcpy(px, &word, 4);
            }
            else
            {
                px[0] = uint8_t(17 + 13 * x);
                px[1] = uint8_t(53 + 7 * y);
                px[2] = uint8_t(219 - 9 * x);
                px[3] = 37;
                if (tag == 2)
                    std::swap(px[0], px[2]);
            }
        }
}
struct PresentTrace
{
    unsigned calls = 0, submitWaits = 0, presentWaits = 0, copies = 0, blits = 0;
    bool preserved = false, earlyReuse = false;
    int64_t downstream = 0;
    VkPresentInfoKHR original{};
    VkQueue queue{};
    VkSemaphore wait{};

    // The fixture signals exactly one original binary semaphore per draw.
    unsigned matchingWaits(uint32_t count, const VkSemaphore *waits) const
    {
        require(original.waitSemaphoreCount == 1);
        return count ? unsigned(std::count(waits, waits + count, wait)) : 0;
    }
    VkResult dispatch(PFN_vkQueuePresentKHR fn, VkQueue actualQueue,
                      const VkPresentInfoKHR *args, VkSemaphore replacement)
    {
        ++calls;
        presentWaits += matchingWaits(args->waitSemaphoreCount, args->pWaitSemaphores);
        preserved = actualQueue == queue && args->sType == original.sType &&
                    args->pNext == original.pNext &&
                    args->swapchainCount == original.swapchainCount &&
                    args->pSwapchains == original.pSwapchains &&
                    args->pImageIndices == original.pImageIndices && args->pResults == original.pResults &&
                    args->waitSemaphoreCount == 1 &&
                    args->pWaitSemaphores[0] == (replacement ? replacement : wait);
        auto result = fn(actualQueue, args);
        for (uint32_t i = 0; i < original.swapchainCount; ++i)
            preserved &= original.pResults[i] != VK_INCOMPLETE;
        downstream = result;
        return result;
    }
};
struct Session
{
    Gpu &gpu;
    HANDLE output, ack;
    DWORD broker;
    std::wstring name;
    bool validation;
    std::future<bool> worker;
    uint64_t next = 1;
    std::atomic_bool ended = false;
    std::atomic_uint negotiations = 0;
    PresentTrace trace;
    ComPtr<ID3D12Fence> previousFence;
    uint64_t previousValue = 0;
    void beginCopy()
    {
        if (previousFence)
        {
            auto completed = previousFence->GetCompletedValue();
            trace.earlyReuse |= completed == UINT64_MAX || completed < previousValue;
        }
    }
    bool bound() const
    {
        ULONG server = 0, other = 0;
        return GetFileType(output) == FILE_TYPE_PIPE && GetFileType(ack) == FILE_TYPE_PIPE &&
               GetNamedPipeServerProcessId(output, &server) && GetNamedPipeServerProcessId(ack, &other) &&
               server == broker && other == broker;
    }
    void start(const std::string &extra)
    {
        require(bound());
        std::array<uint8_t, 16> p = {};
        memcpy(p.data(), "FSGN\x02\0", 6);
        put(p, 6, uint16_t(sizeof(void *) * 8));
        put(p, 8, gpu.id);
        if (name == L"preamble-magic")
            p[0] = 'X';
        if (name == L"preamble-version")
            p[4] = 1;
        if (name == L"preamble-process-bits")
            p[6] = 48;
        if (name.starts_with(L"32-bit-"))
            p[6] = 32;
        if (name == L"foreign-luid")
            p[8] ^= 1;
        std::cout << "{\"event\":\"started\",\"elevated\":false,\"adapterSoftware\":false,\"producerPid\":"
                  << GetCurrentProcessId() << ",\"brokerPid\":" << broker
                  << ",\"producerAdapterLuid\":" << gpu.id << ",\"brokerAdapterLuid\":" << gpu.id << extra
                  << "}" << std::endl;
        sendBytes(output, p.data(), 16);
    }
    bool freeSlot() const
    {
        return !ended && !worker.valid();
    }
    // One outstanding slot. Only the observer thread joins it, never Present.
    void submit(Header h, std::shared_ptr<Shared> shared)
    {
        require(freeSlot());
        next = get<uint64_t>(h, 24) + 1;
        previousFence = shared->fence;
        previousValue = next - 1;
        worker = std::async(std::launch::async, [this, h, shared] {
            try
            {
                auto seq = get<uint64_t>(h, 24);
                sendBytes(output, h.data(), 96);
                waitFence(shared->fence.Get(), seq);
                if (waitAck(ack, seq))
                    return true;
            }
            catch (...)
            {
            }
            ended = true;
            return false;
        });
    }
    bool complete()
    {
        return worker.valid() && worker.get();
    }
    void report(const std::string &fields, int64_t forwarded, bool captured)
    {
        std::ostringstream o;
        o << "{\"event\":\"present\",\"nextPresentCalls\":" << trace.calls
          << ",\"expectedPresentResult\":" << trace.downstream
          << ",\"presentResult\":" << forwarded
          << ",\"presentArgumentsPreserved\":" << std::boolalpha << trace.preserved
          << ",\"captures\":" << int(captured) << fields;
        if (captured)
        {
            require(complete());
            auto seq = next - 1;
            o << ",\"resourceOpened\":true,\"fenceOpened\":true,\"readyValue\":" << seq
              << ",\"commitSequence\":" << seq << ",\"ackSequence\":" << seq
              << ",\"ackAfterCommit\":true,\"reusedBeforeFenceCompletion\":" << trace.earlyReuse
              << ",\"producerInputAlphaNonOpaque\":true";
        }
        std::cout << o.str() << "}" << std::endl;
        std::string line;
        require(bool(std::getline(std::cin, line)));
    }
};
void vulkanFixture(Session &);
