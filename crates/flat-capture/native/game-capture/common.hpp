#pragma once
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <filesystem>
#include <future>
#include <memory>
#include <mutex>
#include <string>
#include <source_location>
#include <thread>
#include <utility>
#include <vector>
#include <windows.h>
#include <wrl/client.h>
using Microsoft::WRL::ComPtr;
using namespace std::chrono_literals;
namespace fs = std::filesystem;
using Bytes = std::vector<uint8_t>;
using Header = std::array<uint8_t, 96>;
struct Failure
{
};
inline void require(bool ok,std::source_location loc=std::source_location::current())
{
    if (!ok){
        fprintf(stderr,"capture check %u (%lu)\n",loc.line(),GetLastError());
        throw Failure{};
    }
}
inline void hr(HRESULT h,std::source_location loc=std::source_location::current())
{
    if(FAILED(h))fprintf(stderr,"HRESULT %08lx\n",h);require(SUCCEEDED(h),loc);
}
struct Handle
{
    HANDLE h = nullptr;
    Handle() = default;
    explicit Handle(HANDLE v) : h(v)
    {
        require(h && h != INVALID_HANDLE_VALUE);
    }
    Handle(const Handle &) = delete;
    Handle(Handle &&other) noexcept : h(std::exchange(other.h, nullptr))
    {
    }
    Handle &operator=(Handle &&other) noexcept
    {
        std::swap(h, other.h);
        return *this;
    }
    ~Handle()
    {
        if (h)
            CloseHandle(h);
    }
};
template <class T, class B> inline T get(const B &b, int i)
{
    T n;
    memcpy(&n, b.data() + i, sizeof n);
    return n;
}
template <class B, class T> inline void put(B &b, int i, T n)
{
    memcpy(b.data() + i, &n, sizeof n);
}
inline uint64_t luid(LUID l)
{
    return (uint64_t(DWORD(l.HighPart)) << 32) | l.LowPart;
}
inline void sendBytes(HANDLE pipe, const void *data, DWORD size)
{
    DWORD n;
    require(WriteFile(pipe, data, size, &n, nullptr) && n == size);
}
inline bool receiveBytes(HANDLE pipe, void *data, DWORD size)
{
    DWORD n = 0;
    if (!ReadFile(pipe, data, size, &n, nullptr) && GetLastError() == ERROR_BROKEN_PIPE)
        return false;
    require(n == size);
    return true;
}
inline bool waitAck(HANDLE pipe, uint64_t seq)
{
    auto end = GetTickCount64() + 250;
    while (GetTickCount64() < end)
    {
        DWORD n = 0;
        if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &n, nullptr))
            return false;
        if (n >= 8)
        {
            uint64_t ack;
            return receiveBytes(pipe, &ack, 8) && ack == seq;
        }
        Sleep(1);
    }
    return false;
}
inline void waitFence(ID3D12Fence *fence, uint64_t seq)
{
    Handle event(CreateEventW(nullptr, FALSE, FALSE, nullptr));
    hr(fence->SetEventOnCompletion(seq, event.h));
    require(WaitForSingleObject(event.h, 250) == WAIT_OBJECT_0);
    auto value = fence->GetCompletedValue();
    require(value != UINT64_MAX && value >= seq);
}
struct Gpu
{
    ComPtr<IDXGIFactory6> factory;
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue;
    uint64_t id = 0;
    explicit Gpu(uint64_t target = 0, bool direct = true)
    {
        hr(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)));
        for (UINT i = 0;; ++i)
        {
            ComPtr<IDXGIAdapter1> a;
            hr(factory->EnumAdapterByGpuPreference(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                                                   IID_PPV_ARGS(&a)));
            DXGI_ADAPTER_DESC1 desc;
            hr(a->GetDesc1(&desc));
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)
                continue;
            if (target && luid(desc.AdapterLuid) != target)
                continue;
            if (FAILED(D3D12CreateDevice(a.Get(), D3D_FEATURE_LEVEL_11_0, IID_PPV_ARGS(&device))))
                continue;
            id = luid(device->GetAdapterLuid());
            require(id == luid(desc.AdapterLuid) && device->GetNodeCount() == 1);
            break;
        }
        if (direct)
        {
            D3D12_COMMAND_QUEUE_DESC d = {};
            d.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
            hr(device->CreateCommandQueue(&d, IID_PPV_ARGS(&queue)));
        }
    }
    ComPtr<ID3D12Resource> resource(D3D12_RESOURCE_DESC d, D3D12_HEAP_TYPE heap, D3D12_RESOURCE_STATES state,
                                    bool shared = false)
    {
        D3D12_HEAP_PROPERTIES p = {};
        p.Type = heap;
        p.CreationNodeMask = p.VisibleNodeMask = 1;
        ComPtr<ID3D12Resource> r;
        hr(device->CreateCommittedResource(&p, shared ? D3D12_HEAP_FLAG_SHARED : D3D12_HEAP_FLAG_NONE, &d,
                                           state, nullptr, IID_PPV_ARGS(&r)));
        return r;
    }
    ComPtr<ID3D12Resource> buffer(UINT64 size, bool readback)
    {
        D3D12_RESOURCE_DESC d = {};
        d.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        d.Width = size;
        d.Height = d.DepthOrArraySize = d.MipLevels = d.SampleDesc.Count = 1;
        d.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        return resource(d, readback ? D3D12_HEAP_TYPE_READBACK : D3D12_HEAP_TYPE_UPLOAD,
                        readback ? D3D12_RESOURCE_STATE_COPY_DEST : D3D12_RESOURCE_STATE_GENERIC_READ);
    }
};
struct Commands
{
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList> list;
    explicit Commands(Gpu &g)
    {
        hr(g.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&allocator)));
        hr(g.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator.Get(), nullptr,
                                       IID_PPV_ARGS(&list)));
    }
    void transition(ID3D12Resource *r, D3D12_RESOURCE_STATES from, D3D12_RESOURCE_STATES to)
    {
        D3D12_RESOURCE_BARRIER b = {};
        b.Transition = {r, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, from, to};
        list->ResourceBarrier(1, &b);
    }
    void submit(ID3D12CommandQueue *q)
    {
        hr(list->Close());
        ID3D12CommandList *lists[] = {list.Get()};
        q->ExecuteCommandLists(1, lists);
    }
    void finish(Gpu &g)
    {
        ComPtr<ID3D12Fence> f;
        hr(g.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&f)));
        submit(g.queue.Get());
        hr(g.queue->Signal(f.Get(), 1));
        waitFence(f.Get(), 1);
    }
};
inline DXGI_FORMAT formatOf(unsigned tag)
{
    switch (tag)
    {
    case 1:
        return DXGI_FORMAT_R8G8B8A8_UNORM;
    case 2:
        return DXGI_FORMAT_B8G8R8A8_UNORM;
    case 3:
        return DXGI_FORMAT_R16G16B16A16_FLOAT;
    case 4:
        return DXGI_FORMAT_R10G10B10A2_UNORM;
    default:
        throw Failure{};
    }
}
inline unsigned bpp(unsigned tag)
{
    return tag == 3 ? 8 : 4;
}
inline uint16_t colorOf(unsigned tag)
{
    return tag == 3 ? 3 : tag == 4 ? 2 : 1;
}
struct Shared
{
    ComPtr<ID3D12Resource> texture;
    ComPtr<ID3D12Fence> fence;
    Handle resourceHandle, fenceHandle;
    unsigned tag;
    Shared(Gpu &g, UINT w, UINT h, unsigned fmt) : tag(fmt)
    {
        D3D12_RESOURCE_DESC d = {};
        d.Width = w;
        d.Height = h;
        d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        d.DepthOrArraySize = d.MipLevels = d.SampleDesc.Count = 1;
        d.Format = formatOf(fmt);
        texture = g.resource(d, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, true);
        hr(g.device->CreateFence(0, D3D12_FENCE_FLAG_SHARED, IID_PPV_ARGS(&fence)));
        hr(g.device->CreateSharedHandle(texture.Get(), nullptr, GENERIC_ALL, nullptr, &resourceHandle.h));
        hr(g.device->CreateSharedHandle(fence.Get(), nullptr, GENERIC_ALL, nullptr, &fenceHandle.h));
    }
    Header descriptor(uint64_t seq, bool vulkan) const
    {
        Header h = {};
        memcpy(h.data(), "FSGC\x02\0\x60\0", 8);
        auto d = texture->GetDesc();
        put(h, 8, UINT(d.Width));
        put(h, 12, d.Height);
        put(h, 16, tag);
        put(h, 20, vulkan ? 8u : 4u);
        put(h, 24, seq);
        put(h, 32, uint64_t(uintptr_t(resourceHandle.h)));
        put(h, 56, uint16_t(vulkan ? 3 : 2));
        put(h, 58, colorOf(tag));
        put(h, 60, tag > 2 ? 203.f : 0.f);
        put(h, 88, uint64_t(uintptr_t(fenceHandle.h)));
        return h;
    }
};
