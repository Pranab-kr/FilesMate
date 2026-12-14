#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <shobjidl.h>
#include <shlwapi.h>
#include <wrl.h>
#include <algorithm>
#include <iterator>
#include <memory>
#include <string>
#include <string_view>

using namespace Microsoft::WRL;
extern "C" IMAGE_DOS_HEADER __ImageBase;

struct Action {
    PCWSTR title;
    PCWSTR option;
};
constexpr Action actions[] = {
    {L"Organize with FilesMate", L"--organize"},
    {L"Smart Rename", L"--smart-rename"},
    {L"Ask FilesMate", L"--ask"},
};
constexpr ULONG count = static_cast<ULONG>(std::size(actions));

static HRESULT launch(PCWSTR option, IShellItemArray* items) {
    DWORD size = 0;
    HRESULT hr = items->GetCount(&size);
    if (FAILED(hr)) return hr;
    if (!size) return E_INVALIDARG;

    // The COM surrogate hosts this DLL. Resolve the app relative to the DLL.
    std::wstring exe(32768, L'\0');
    DWORD length = GetModuleFileNameW(reinterpret_cast<HMODULE>(&__ImageBase),
                                      exe.data(), static_cast<DWORD>(exe.size()));
    if (!length || length >= exe.size()) return HRESULT_FROM_WIN32(GetLastError());
    exe.resize(length);
    auto directory = exe.substr(0, exe.find_last_of(L'\\'));
    exe = directory + L"\\filesmate-desktop.exe";
    std::wstring line = L"\"" + exe + L"\" " + option;
    for (DWORD i = 0; i < size; ++i) {
        ComPtr<IShellItem> item;
        hr = items->GetItemAt(i, &item);
        if (FAILED(hr)) return hr;
        PWSTR raw = nullptr;
        hr = item->GetDisplayName(SIGDN_FILESYSPATH, &raw);
        if (FAILED(hr)) return hr;
        std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> path(raw, CoTaskMemFree);
        // Windows paths cannot contain quotes. Escape trailing slashes before
        // the closing quote (e.g. a drive root) for Windows argv parsing.
        std::wstring_view value(path.get());
        if (value.find(L'"') != value.npos) return E_INVALIDARG;
        line += L" \"";
        line += value;
        while (!value.empty() && value.back() == L'\\') {
            line += L'\\';
            value.remove_suffix(1);
        }
        line += L'"';
        if (line.size() >= 32767) return HRESULT_FROM_WIN32(ERROR_FILENAME_EXCED_RANGE);
    }
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process{};
    if (!CreateProcessW(exe.c_str(), line.data(), nullptr, nullptr, FALSE, 0,
                        nullptr, directory.c_str(), &startup, &process))
        return HRESULT_FROM_WIN32(GetLastError());
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    return S_OK;
}

class __declspec(uuid("47D5F081-923F-4496-B7E8-A97CA7DF1983")) FilesMateCommand final
    : public RuntimeClass<RuntimeClassFlags<ClassicCom>, IExplorerCommand> {
    const ULONG index;
public:
    explicit FilesMateCommand(ULONG action = count) : index(action) {}
    IFACEMETHODIMP GetTitle(IShellItemArray*, PWSTR* title) override {
        return SHStrDupW(index == count ? L"FilesMate" : actions[index].title, title);
    }
    IFACEMETHODIMP GetIcon(IShellItemArray*, PWSTR* icon) override {
        *icon = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP GetToolTip(IShellItemArray*, PWSTR* tip) override {
        *tip = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP GetCanonicalName(GUID* name) override {
        *name = __uuidof(FilesMateCommand);
        if (index != count) name->Data1 += index + 1;
        return S_OK;
    }
    IFACEMETHODIMP GetState(IShellItemArray* items, BOOL, EXPCMDSTATE* state) override {
        DWORD size = 0;
        *state = items && SUCCEEDED(items->GetCount(&size)) && size ? ECS_ENABLED : ECS_HIDDEN;
        return S_OK;
    }
    IFACEMETHODIMP Invoke(IShellItemArray* items, IBindCtx*) override {
        if (index == count || !items) return E_INVALIDARG;
        try { return launch(actions[index].option, items); }
        catch (const std::bad_alloc&) { return E_OUTOFMEMORY; }
        catch (...) { return E_FAIL; }
    }
    IFACEMETHODIMP GetFlags(EXPCMDFLAGS* flags) override {
        *flags = index == count ? ECF_HASSUBCOMMANDS : ECF_DEFAULT;
        return S_OK;
    }
    IFACEMETHODIMP EnumSubCommands(IEnumExplorerCommand** result) override;
};

class Commands final : public RuntimeClass<RuntimeClassFlags<ClassicCom>, IEnumExplorerCommand> {
    ULONG cursor;
public:
    explicit Commands(ULONG start = 0) : cursor(start) {}
    IFACEMETHODIMP Next(ULONG requested, IExplorerCommand** result, ULONG* fetched) override {
        if (!result || (!fetched && requested != 1)) return E_POINTER;
        if (fetched) *fetched = 0;
        ULONG n = 0;
        while (n < requested && cursor < count) {
            auto command = Make<FilesMateCommand>(cursor);
            if (!command) {
                cursor -= n;
                while (n) result[--n]->Release();
                return E_OUTOFMEMORY;
            }
            result[n++] = command.Detach();
            ++cursor;
        }
        if (fetched) *fetched = n;
        return n == requested ? S_OK : S_FALSE;
    }
    IFACEMETHODIMP Skip(ULONG n) override {
        ULONG advance = std::min(n, count - cursor);
        cursor += advance;
        return advance == n ? S_OK : S_FALSE;
    }
    IFACEMETHODIMP Reset() override { cursor = 0; return S_OK; }
    IFACEMETHODIMP Clone(IEnumExplorerCommand** result) override {
        *result = Make<Commands>(cursor).Detach();
        return *result ? S_OK : E_OUTOFMEMORY;
    }
};

HRESULT FilesMateCommand::EnumSubCommands(IEnumExplorerCommand** result) {
    *result = nullptr;
    if (index != count) return E_NOTIMPL;
    *result = Make<Commands>().Detach();
    return *result ? S_OK : E_OUTOFMEMORY;
}

CoCreatableClass(FilesMateCommand);

STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, void** object) {
    return Module<InProc>::GetModule().GetClassObject(clsid, iid, object);
}
STDAPI DllCanUnloadNow() {
    return Module<InProc>::GetModule().Terminate() ? S_OK : S_FALSE;
}
