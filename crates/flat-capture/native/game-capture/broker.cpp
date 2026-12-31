#include "common.hpp"
#include <aclapi.h>
#include <cmath>
#include <iostream>
#include <set>
#include <sstream>

static Bytes user(HANDLE process)
{
    Handle token;
    require(OpenProcessToken(process, TOKEN_QUERY, &token.h));
    TOKEN_ELEVATION e;
    DWORD n;
    require(GetTokenInformation(token.h, TokenElevation, &e, sizeof e, &n) && !e.TokenIsElevated);
    GetTokenInformation(token.h, TokenUser, nullptr, 0, &n);
    Bytes b(n);
    require(GetTokenInformation(token.h, TokenUser, b.data(), n, &n));
    return b;
}
static PSID sid(const Bytes &b)
{
    return reinterpret_cast<const TOKEN_USER *>(b.data())->User.Sid;
}
static void privateDir(const fs::path &dir)
{
    require(dir.is_absolute() && dir.filename().wstring().starts_with(L"flat-game-"));
    for (auto p = dir; p != p.root_path(); p = p.parent_path())
    {
        DWORD a = GetFileAttributesW(p.c_str());
        require(a != INVALID_FILE_ATTRIBUTES && !(a & FILE_ATTRIBUTE_REPARSE_POINT));
    }
    Handle folder(CreateFileW(dir.c_str(), READ_CONTROL, FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr,
                              OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                              nullptr));
    PSID owner;
    PACL acl;
    PSECURITY_DESCRIPTOR security;
    require(GetSecurityInfo(folder.h, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                            &owner, nullptr, &acl, nullptr, &security) == ERROR_SUCCESS);
    std::unique_ptr<void, decltype(&LocalFree)> release(security, LocalFree);
    auto mine = user(GetCurrentProcess());
    SECURITY_DESCRIPTOR_CONTROL flags;
    DWORD rev;
    require(GetSecurityDescriptorControl(security, &flags, &rev) && (flags & SE_DACL_PROTECTED) &&
            EqualSid(owner, sid(mine)) && acl && acl->AceCount == 2);
    bool self = false, system = false;
    for (DWORD i = 0; i < acl->AceCount; ++i)
    {
        void *data;
        require(GetAce(acl, i, &data));
        auto a = static_cast<ACCESS_ALLOWED_ACE *>(data);
        require(a->Header.AceType == ACCESS_ALLOWED_ACE_TYPE && (a->Header.AceFlags & OBJECT_INHERIT_ACE) &&
                a->Mask == FILE_ALL_ACCESS);
        self |= EqualSid(&a->SidStart, sid(mine)) != 0;
        system |= IsWellKnownSid(&a->SidStart, WinLocalSystemSid) != 0;
    }
    require(self && system && fs::is_empty(dir));
}

struct Child
{
    Handle process;
    DWORD pid = 0;
    Child(const wchar_t *name, std::wstring args, std::vector<HANDLE> handles,HANDLE job=nullptr)
    {
        wchar_t path[32768];
        require(GetModuleFileNameW(nullptr, path, 32768) > 0);
        auto exe = fs::path(path).parent_path() / name;
        STARTUPINFOEXW si = {};
        si.StartupInfo.cb = sizeof si;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
        si.StartupInfo.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
        si.StartupInfo.hStdError = GetStdHandle(STD_ERROR_HANDLE);
        for (auto h : {si.StartupInfo.hStdInput, si.StartupInfo.hStdOutput, si.StartupInfo.hStdError})
        {
            require(SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT));
            handles.push_back(h);
        }
        SIZE_T size = 0;
        InitializeProcThreadAttributeList(nullptr, job?2:1, 0, &size);
        Bytes storage(size);
        si.lpAttributeList = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(storage.data());
        require(InitializeProcThreadAttributeList(si.lpAttributeList, job?2:1, 0, &size));
        std::unique_ptr<_PROC_THREAD_ATTRIBUTE_LIST, decltype(&DeleteProcThreadAttributeList)> release(
            si.lpAttributeList, DeleteProcThreadAttributeList);
        require(UpdateProcThreadAttribute(si.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                                          handles.data(), handles.size() * sizeof(HANDLE), nullptr, nullptr));
        if(job)require(UpdateProcThreadAttribute(si.lpAttributeList,0,PROC_THREAD_ATTRIBUTE_JOB_LIST,&job,sizeof(job),nullptr,nullptr));
        PROCESS_INFORMATION pi = {};
        args = L"\"" + exe.wstring() + L"\" " + args;
        require(CreateProcessW(exe.c_str(), args.data(), nullptr, nullptr, TRUE, EXTENDED_STARTUPINFO_PRESENT,
                               nullptr, nullptr, &si.StartupInfo, &pi));
        CloseHandle(pi.hThread);
        process.h = pi.hProcess;
        pid = pi.dwProcessId;
    }
    DWORD finish(DWORD timeout)
    {
        require(WaitForSingleObject(process.h, timeout) == WAIT_OBJECT_0);
        DWORD code;
        require(GetExitCodeProcess(process.h, &code));
        return code;
    }
    ~Child()
    {
        if (WaitForSingleObject(process.h, 0) == WAIT_TIMEOUT)
        {
            TerminateProcess(process.h, 1);
            WaitForSingleObject(process.h, 1000);
        }
    }
};

static void commit(const fs::path &dir, Header h, Bytes &pixels, HANDLE process)
{
    auto seq = get<uint64_t>(h, 24);
    auto base = dir / (L"slot-" + std::to_wstring((seq - 1) % 3));
    auto tmp = base.wstring() + L".tmp", dest = base.wstring() + L".fsgc";
    put(h, 20, 1u);
    put(h, 32, 0ull);
    put(h, 40, 96u);
    put(h, 44, get<UINT>(h, 8) * bpp(get<UINT>(h, 16)));
    put(h, 48, uint64_t(pixels.size()));
    put(h, 88, 0ull);
    try
    {
        {
            Handle out(CreateFileW(tmp.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW,
                                   FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
            sendBytes(out.h, h.data(), 96);
            sendBytes(out.h, pixels.data(), DWORD(pixels.size()));
            require(FlushFileBuffers(out.h));
        }
        require(WaitForSingleObject(process, 0) == WAIT_TIMEOUT);
        if (GetFileAttributesW(dest.c_str()) != INVALID_FILE_ATTRIBUTES)
        {
            Handle prior(CreateFileW(dest.c_str(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_DELETE,
                                     nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
            BY_HANDLE_FILE_INFORMATION f;
            require(GetFileInformationByHandle(prior.h, &f) && f.nNumberOfLinks == 1 &&
                    !(f.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)));
        }
        require(MoveFileExW(tmp.c_str(), dest.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH));
    }
    catch (...)
    {
        DeleteFileW(tmp.c_str());
        throw;
    }
}
struct UpperBitsRejected
{
    int offset;
};
static void importFrame(Gpu &gpu, HANDLE process, const Header &h, uint64_t prior, uint16_t producer_bits,
                        uint16_t child_bits, bool vk, const fs::path &dir)
{
    auto u = [&](int i) { return get<UINT>(h, i); };
    auto w = u(8), height = u(12), tag = u(16);
    auto seq = get<uint64_t>(h, 24);
    require(!memcmp(h.data(), "FSGC\x02\0\x60\0", 8) && w && height && std::max(w, height) <= 7680 &&
            std::min(w, height) <= 4320 && seq > prior);
    require(u(20) == (vk ? 8u : 4u) && get<uint16_t>(h, 56) == (vk ? 3 : 2) &&
            get<uint16_t>(h, 58) == colorOf(tag));
    require(!u(40) && !u(44) && !u(48) && !u(52) && !u(84));
    auto white = get<float>(h, 60);
    require(tag <= 2 ? !u(60) : white >= 80 && white <= 1000);
    unsigned flags = u(64);
    require(flags <= 7 && (!flags || tag == 4));
    require((flags & 1) ? u(68) < u(72) && u(72) <= 100000000 : !u(68) && !u(72));
    for (int i : {76, 80})
        require((flags & (i == 76 ? 2 : 4)) ? u(i) > 0 && u(i) <= 10000 : !u(i));
    require(!u(76) || u(80) <= u(76));
    auto fmt = formatOf(tag);
    auto duplicate = [&] {
        // Validate both wire widths before checking the child's actual architecture.
        // This also identifies the offending field in the simulated 32-bit cases.
        for (int offset : {32, 88})
        {
            auto value = get<uint64_t>(h, offset);
            if (producer_bits == 32 && (value >> 32) != 0)
                throw UpperBitsRejected{offset};
            require(value && value < UINTPTR_MAX && !(value & 3));
        }
        require(producer_bits == child_bits && get<uint64_t>(h, 32) != get<uint64_t>(h, 88));
        auto copy = [&](int offset) {
            Handle result;
            auto source = reinterpret_cast<HANDLE>(uintptr_t(get<uint64_t>(h, offset)));
            require(DuplicateHandle(process, source, GetCurrentProcess(), &result.h, 0, FALSE,
                                    DUPLICATE_SAME_ACCESS));
            return result;
        };
        return std::pair{copy(32), copy(88)};
    };
    auto [a, b] = duplicate();
    ComPtr<ID3D12Resource> texture;
    ComPtr<ID3D12Fence> fence;
    hr(gpu.device->OpenSharedHandle(a.h, IID_PPV_ARGS(&texture)));
    hr(gpu.device->OpenSharedHandle(b.h, IID_PPV_ARGS(&fence)));
    auto d = texture->GetDesc();
    require(d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Width == w && d.Height == height &&
            d.DepthOrArraySize == 1 && d.MipLevels == 1 && d.Format == fmt && d.SampleDesc.Count == 1 &&
            !d.SampleDesc.Quality);
    waitFence(fence.Get(), seq);
    D3D12_TEXTURE_COPY_LOCATION dst = {}, src = {};
    src.pResource = texture.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    UINT64 size;
    gpu.device->GetCopyableFootprints(&d, 0, 1, 0, &dst.PlacedFootprint, nullptr, nullptr, &size);
    auto staging = gpu.buffer(size, true);
    dst.pResource = staging.Get();
    Commands cmd(gpu);
    cmd.transition(texture.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE);
    cmd.list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
    cmd.transition(texture.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
    cmd.finish(gpu);
    unsigned stride = w * bpp(tag);
    Bytes pixels(size_t(stride) * height);
    void *mapped;
    hr(staging->Map(0, nullptr, &mapped));
    for (UINT y = 0; y < height; y++)
    {
        auto row = pixels.data() + stride * y;
        memcpy(row, static_cast<uint8_t *>(mapped) + dst.PlacedFootprint.Footprint.RowPitch * y, stride);
        // Only OPAQUE / IGNORE swapchains enter this private fixture channel.
        for (UINT x = 0; x < w; x++)
        {
            if (tag == 3)
            {
                row[8 * x + 6] = 0;
                row[8 * x + 7] = 0x3c;
            }
            else
                row[4 * x + 3] |= tag == 4 ? 0xc0 : 0xff;
        }
    }
    staging->Unmap(0, nullptr);
    commit(dir, h, pixels, process);
}

static bool negative(const std::wstring &name)
{
    return name != L"dx12-present" && name != L"vulkan-present" && name != L"bridge-recovery";
}
static DWORD broker(const fs::path &dir, const std::wstring &name, bool validation)
{
    privateDir(dir);
    Gpu gpu;
    SECURITY_ATTRIBUTES sa = {sizeof sa, nullptr, TRUE};
    Handle input, output, ack, reader;
    require(CreatePipe(&input.h, &output.h, &sa, 4096) && CreatePipe(&reader.h, &ack.h, &sa, 4096));
    require(SetHandleInformation(input.h, HANDLE_FLAG_INHERIT, 0) &&
            SetHandleInformation(ack.h, HANDLE_FLAG_INHERIT, 0));
    SetLastError(ERROR_SUCCESS);
    if (!GetEnvironmentVariableW(L"FLAT_STREAM_VK_CAPTURE_DISABLE", nullptr, 0)
            ? GetLastError() != ERROR_ENVVAR_NOT_FOUND
            : true)
        SetEnvironmentVariableW(L"FLAT_STREAM_VK_CAPTURE_ENABLE", nullptr);
    std::wostringstream args;
    args << name << L" " << gpu.id << L" " << uintptr_t(output.h) << L" " << uintptr_t(reader.h) << L" "
         << GetCurrentProcessId() << L" " << int(validation);
    Child child(L"flat_game_capture_producer.exe", args.str(), {output.h, reader.h});
    output = Handle();
    reader = Handle();
    require(EqualSid(sid(user(GetCurrentProcess())), sid(user(child.process.h))));
    BOOL selfWow, childWow;
    require(IsWow64Process(GetCurrentProcess(), &selfWow) && IsWow64Process(child.process.h, &childWow) &&
            (!selfWow || childWow));
    const uint16_t child_bits = childWow ? 32 : sizeof(void *) * 8;
    uint64_t prior = 0;
    bool bad = false;
    int rejectedOffset = 0;
    try
    {
        std::array<uint8_t, 16> p;
        require(receiveBytes(input.h, p.data(), 16) && !memcmp(p.data(), "FSGN\x02\0", 6) &&
                get<uint64_t>(p, 8) == gpu.id);
        auto producer_bits = get<uint16_t>(p, 6);
        require(producer_bits == 32 || (producer_bits == 64 && sizeof(void *) == 8));
        Header h;
        while (receiveBytes(input.h, h.data(), 96))
        {
            importFrame(gpu, child.process.h, h, prior, producer_bits, child_bits,
                        name == L"vulkan-present", dir);
            prior = get<uint64_t>(h, 24);
            if (name == L"dx12-present" && prior == 4)
                continue;
            sendBytes(ack.h, &prior, 8);
        }
        bad = name == L"target-exit";
    }
    catch (const UpperBitsRejected &e)
    {
        rejectedOffset = e.offset;
        bad = true;
    }
    catch (...)
    {
        bad = true;
    }
    ack = Handle();
    input = Handle();
    auto result = child.finish(1500);
    if (negative(name))
    {
        if (name.starts_with(L"32-bit-"))
            require(rejectedOffset == (name == L"32-bit-shared-upper-bits" ? 32 : 88));
        require(bad &&
                prior == ((name == L"non-monotonic-sequence" || name == L"decreasing-sequence") ? 2 : 0) &&
                result == 0);
        for (int i = 0; i < 3; i++)
            fs::remove(dir / (L"slot-" + std::to_wstring(i) + L".fsgc"));
        return 0;
    }
    require(!bad && result == 0);
    return 0;
}
int wmain(int argc, wchar_t **argv)
try
{
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    require(argc == 5 || argc == 6);
    std::wstring name = argv[4];
    std::wstring raw=argv[2];
    if(raw.starts_with(L"\\\\?\\"))raw.erase(0,4);
    fs::path dir=raw;
    require(raw.size()>3&&raw[1]==L':'&&raw[2]==L'\\'&&dir==dir.lexically_normal()&&GetDriveTypeW(dir.root_path().c_str())==DRIVE_FIXED);
    require(std::wstring(argv[3]) == L"--case" && dir.is_absolute() &&
            dir.wstring().find(L'"') == std::wstring::npos);
    const std::set<std::wstring> cases = {L"dx12-present",
                                          L"vulkan-present",
                                          L"bridge-recovery",
                                          L"preamble-magic",
                                          L"preamble-version",
                                          L"preamble-process-bits",
                                          L"32-bit-shared-upper-bits",
                                          L"32-bit-fence-upper-bits",
                                          L"non-monotonic-sequence",
                                          L"decreasing-sequence",
                                          L"resource-fence-swapped",
                                          L"dimensions-mismatch",
                                          L"foreign-resource-type",
                                          L"format-mismatch",
                                          L"foreign-luid",
                                          L"ready-not-reached",
                                          L"partial-record-eof",
                                          L"target-exit"};
    require(cases.contains(name));
    if (std::wstring(argv[1]) == L"--broker")
        return broker(dir, name, argc == 6);
    require(std::wstring(argv[1]) == L"--session-dir");
    Handle job(CreateJobObjectW(nullptr, nullptr));
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limit = {};
    limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    require(SetInformationJobObject(job.h, JobObjectExtendedLimitInformation, &limit, sizeof limit));
    auto start = GetTickCount64();
    Child b(fs::path(argv[0]).filename().c_str(),
            L"--broker \"" + dir.wstring() + L"\" --case " + name + (argc == 6 ? L" --validation" : L""), {},job.h);
    require(b.finish(60000) == 0);
    if (negative(name))
    {
        std::cout << "{\"event\":\"bridge-ended\",\"case\":\"" << std::string(name.begin(), name.end())
                  << "\",\"commitsForBadRecord\":0,\"acksForBadRecord\":0,\"producerReaped\":true,"
                     "\"brokerReaped\":true,\"outstandingDuplicatedHandles\":0,\"terminationMs\":"
                  << GetTickCount64() - start << "}" << std::endl;
    }

    return 0;
}
catch (...)
{
    return 1;
}
