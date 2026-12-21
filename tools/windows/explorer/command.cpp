#include "launch.h"
#include <shlwapi.h>
#include <wrl.h>
using namespace Microsoft::WRL;

class __declspec(uuid("DB2B7C28-F3F3-44C3-869B-A56F545AE19C"))
PhoneCommand final : public RuntimeClass<RuntimeClassFlags<ClassicCom>, IExplorerCommand> {
public:
    HRESULT STDMETHODCALLTYPE GetTitle(IShellItemArray*, PWSTR* title) override {
        return SHStrDupW(L"发送到手机（MiConnectLite）", title);
    }
    HRESULT STDMETHODCALLTYPE GetIcon(IShellItemArray*, PWSTR* icon) override {
        try { return SHStrDupW((client_path() + L",0").c_str(), icon); }
        catch (...) { return E_OUTOFMEMORY; }
    }
    HRESULT STDMETHODCALLTYPE GetToolTip(IShellItemArray*, PWSTR* tip) override {
        return SHStrDupW(L"在多设备版中选择接收设备", tip);
    }
    HRESULT STDMETHODCALLTYPE GetCanonicalName(GUID* name) override {
        *name = __uuidof(PhoneCommand);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetState(IShellItemArray* items, BOOL, EXPCMDSTATE* state) override {
        DWORD count = 0;
        *state = items && SUCCEEDED(items->GetCount(&count)) && count ? ECS_ENABLED : ECS_HIDDEN;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Invoke(IShellItemArray* items, IBindCtx*) override {
        try {
            DWORD count = 0;
            if (!items || FAILED(items->GetCount(&count)) || !count) return E_INVALIDARG;
            std::vector<std::wstring> paths;
            for (DWORD i = 0; i < count; ++i) {
                ComPtr<IShellItem> item;
                HRESULT hr = items->GetItemAt(i, &item);
                if (FAILED(hr)) return hr;
                PWSTR path = nullptr;
                hr = item->GetDisplayName(SIGDN_FILESYSPATH, &path);
                if (FAILED(hr)) return hr;
                std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> owned(path, CoTaskMemFree);
                paths.emplace_back(owned.get());
            }
            return stage_files(paths);
        } catch (...) { return E_OUTOFMEMORY; }
    }
    HRESULT STDMETHODCALLTYPE GetFlags(EXPCMDFLAGS* flags) override {
        *flags = ECF_DEFAULT;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE EnumSubCommands(IEnumExplorerCommand** children) override {
        *children = nullptr;
        return E_NOTIMPL;
    }
};
CoCreatableClass(PhoneCommand);
STDAPI DllGetClassObject(REFCLSID id, REFIID iid, void** out) {
    return Module<InProc>::GetModule().GetClassObject(id, iid, out);
}
STDAPI DllCanUnloadNow() {
    return Module<InProc>::GetModule().Terminate() ? S_OK : S_FALSE;
}
