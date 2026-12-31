#include "producer.hpp"
static Session *current = nullptr;
extern "C" __declspec(dllexport) Session *__cdecl FlatOwnedSession()
{
    return current && current->name == L"vulkan-present" && current->bound() ? current : nullptr;
}
#ifdef _M_IX86
#pragma comment(linker, "/export:FlatOwnedSession=_FlatOwnedSession")
#endif

struct Swapchain
{
    Gpu &gpu;
    HWND hwnd;
    ComPtr<ID3D12CommandQueue> direct;
    ComPtr<IDXGISwapChain4> chain;
    unsigned tag = 1;
    DXGI_COLOR_SPACE_TYPE color = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    std::unique_ptr<Commands> capture;
    ComPtr<ID3D12Resource> source;
    ID3D12CommandQueue *markedQueue = nullptr;
    bool markerBeforeCopy = false;
    explicit Swapchain(Gpu &g) : gpu(g), hwnd(window(6, 2)), direct(g.queue)
    {
        auto q = direct->GetDesc();
        require(q.Type == D3D12_COMMAND_LIST_TYPE_DIRECT && q.NodeMask <= 1);
        ComPtr<ID3D12Device> d;
        hr(direct->GetDevice(IID_PPV_ARGS(&d)));
        require(d.Get() == gpu.device.Get() && luid(d->GetAdapterLuid()) == gpu.id);
        DXGI_SWAP_CHAIN_DESC1 desc = {};
        desc.Width = 6;
        desc.Height = 2;
        desc.Format = formatOf(tag);
        desc.SampleDesc.Count = 1;
        desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        desc.BufferCount = 2;
        desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
        desc.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
        ComPtr<IDXGISwapChain1> tmp;
        hr(gpu.factory->CreateSwapChainForHwnd(direct.Get(), hwnd, &desc, nullptr, nullptr, &tmp));
        hr(tmp.As(&chain));
        hr(chain->SetColorSpace1(color));
    }
    ~Swapchain()
    {
        chain.Reset();
        DestroyWindow(hwnd);
    }
    void resize(UINT w, UINT h)
    {
        source.Reset();
        capture.reset();
        Commands(gpu).finish(gpu);
        hr(chain->ResizeBuffers(2, w, h, formatOf(3), 0));
        tag = 3;
        color = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
        UINT support;
        hr(chain->CheckColorSpaceSupport(color, &support));
        require(support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT);
        hr(chain->SetColorSpace1(color));
    }
    void render()
    {
        source.Reset();
        capture.reset();
        hr(chain->GetBuffer(chain->GetCurrentBackBufferIndex(), IID_PPV_ARGS(&source)));
        auto d = source->GetDesc();
        D3D12_TEXTURE_COPY_LOCATION dst = {}, src = {};
        dst.pResource = source.Get();
        src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        UINT64 size;
        gpu.device->GetCopyableFootprints(&d, 0, 1, 0, &src.PlacedFootprint, nullptr, nullptr, &size);
        auto upload = gpu.buffer(size, false);
        src.pResource = upload.Get();
        void *data;
        hr(upload->Map(0, nullptr, &data));
        pattern(data, UINT(d.Width), d.Height, src.PlacedFootprint.Footprint.RowPitch, tag);
        upload->Unmap(0, nullptr);
        Commands cmd(gpu);
        cmd.transition(source.Get(), D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST);
        cmd.list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        cmd.transition(source.Get(), D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT);
        cmd.finish(gpu);
        gpu.queue->SetMarker(0, "render", 6);
        markedQueue = gpu.queue.Get();
    }
    bool copy(Session &s)
    {
        if (!s.freeSlot())
            return false;
        DXGI_SWAP_CHAIN_DESC1 desc;
        hr(chain->GetDesc1(&desc));
        if (desc.AlphaMode != DXGI_ALPHA_MODE_IGNORE && desc.AlphaMode != DXGI_ALPHA_MODE_UNSPECIFIED)
            return false;
        if (desc.Format != formatOf(tag) || color != (tag == 3   ? DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
                                                      : tag == 4 ? DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                                                                 : DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709))
            return false;
        s.beginCopy();
        auto shared = std::make_shared<Shared>(gpu, desc.Width, desc.Height, tag);
        capture = std::make_unique<Commands>(gpu);
        auto &c = *capture;
        c.transition(source.Get(), D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE);
        c.transition(shared->texture.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
        c.list->CopyResource(shared->texture.Get(), source.Get());
        c.transition(shared->texture.Get(), D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
        c.transition(source.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT);
        markerBeforeCopy = std::exchange(markedQueue, nullptr) == direct.Get();
        c.submit(direct.Get());
        hr(direct->Signal(shared->fence.Get(), s.next));
        s.submit(shared->descriptor(s.next, false), shared);
        return true;
    }
    HRESULT present(Session &s, UINT flags, const DXGI_PRESENT_PARAMETERS *args, bool &captured)
    {
        s.trace = {};
        markerBeforeCopy = false;
        auto next = [&](UINT interval, UINT forwardedFlags, const DXGI_PRESENT_PARAMETERS *params) {
            ++s.trace.calls;
            s.trace.preserved = interval == 0 && forwardedFlags == flags && params == args;
            auto result = params ? chain->Present1(interval, forwardedFlags, params)
                                 : chain->Present(interval, forwardedFlags);
            s.trace.downstream = result;
            return result;
        };
        captured = false;
        if (!(flags & DXGI_PRESENT_TEST))
            try
            {
                captured = copy(s);
            }
            catch (...)
            {
                s.ended = true;
            }
        return next(0, flags, args);
    }
};
static void dx(Session &s)
{
    bool repeated = s.name == L"non-monotonic-sequence" || s.name == L"decreasing-sequence";
    if (repeated)
        s.next = 2;
    bool normal = s.name == L"dx12-present";
    Swapchain chain(s.gpu);
    s.start(",\"hdrFormat\":\"scrgb\"");
    for (int i = 0; i < (normal ? 4 : repeated || s.name == L"bridge-recovery" ? 1 : 0); i++)
    {
        if (i == 1)
            chain.resize(6, 2);
        if (i == 3)
            chain.resize(12, 4);
        if (i != 2)
            chain.render();
        bool captured;
        DXGI_PRESENT_PARAMETERS args = {};
        auto result = chain.present(s, i == 2 ? DXGI_PRESENT_TEST : 0, i == 1 ? &args : nullptr, captured);
        hr(result);
        std::ostringstream fields;
        fields << ",\"present\":\""
               << (i == 1   ? "Present1"
                   : i == 2 ? "TEST"
                            : "Present")
               << "\",\"renderQueueIdentity\":" << uintptr_t(s.gpu.queue.Get())
               << ",\"captureQueueIdentity\":" << uintptr_t(chain.direct.Get())
               << ",\"queueMarkerBeforeCopy\":" << std::boolalpha << chain.markerBeforeCopy;
        s.report(fields.str(), result, captured);
    }
    if (normal)
    {
        chain.render();
        bool captured;
        auto start = GetTickCount64();
        hr(chain.present(s, 0, nullptr, captured));
        require(captured);
        unsigned presents = 0;
        while (!s.ended && GetTickCount64() - start < 1500)
        {
            if (SUCCEEDED(chain.present(s, 0, nullptr, captured)))
                ++presents;
            Sleep(2);
        }
        require(!s.complete() && s.ended);
        std::cout
            << "{\"event\":\"ack-timeout\",\"captureSessionEnded\":true,\"successfulPresentsAfterStall\":"
            << presents << ",\"waitMs\":" << GetTickCount64() - start << "}" << std::endl;
        return;
    }
    if (s.name == L"bridge-recovery" || s.name == L"target-exit" || s.name.starts_with(L"preamble-") ||
        s.name == L"foreign-luid")
        return;
    Shared obj(s.gpu, 6, 2, 1);
    uint64_t seq = s.name == L"non-monotonic-sequence" ? 2 : 1;
    auto h = obj.descriptor(seq, false);
    if (s.name.starts_with(L"32-bit-"))
        put(h, s.name == L"32-bit-shared-upper-bits" ? 36 : 92, 1u);
    if (s.name == L"dimensions-mismatch")
        put(h, 8, 5u);
    if (s.name == L"format-mismatch")
        put(h, 16, 2u);
    if (s.name == L"resource-fence-swapped")
        std::swap_ranges(h.begin() + 32, h.begin() + 40, h.begin() + 88);
    Handle foreign;
    if (s.name == L"foreign-resource-type")
    {
        foreign = Handle(CreateEventW(nullptr, FALSE, FALSE, nullptr));
        put(h, 32, uint64_t(uintptr_t(foreign.h)));
    }
    if (s.name != L"ready-not-reached")
        hr(obj.fence->Signal(seq));
    DWORD n;
    DWORD length = s.name == L"partial-record-eof" ? 95 : 96;
    require(WriteFile(s.output, h.data(), length, &n, nullptr) && n == length);
    if (s.name != L"partial-record-eof")
        require(!waitAck(s.ack, seq));
}
int wmain(int argc, wchar_t **argv)
try
{
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    require(argc == 7);
    std::string config;
    require(bool(std::getline(std::cin, config)) && config.size() <= 16384);
    Gpu gpu(std::stoull(argv[2]), std::wstring(argv[1]) != L"vulkan-present");
    Session s{gpu,
              HANDLE(uintptr_t(std::stoull(argv[3]))),
              HANDLE(uintptr_t(std::stoull(argv[4]))),
              DWORD(std::stoul(argv[5])),
              argv[1],
              *argv[6] == '1'};
    require(s.bound() && SetHandleInformation(s.output, HANDLE_FLAG_INHERIT, 0) &&
            SetHandleInformation(s.ack, HANDLE_FLAG_INHERIT, 0));
    current = &s;
    if (s.name == L"vulkan-present")
        vulkanFixture(s);
    else
        dx(s);
    current = nullptr;
    return 0;
}
catch (...)
{
    return 1;
}
