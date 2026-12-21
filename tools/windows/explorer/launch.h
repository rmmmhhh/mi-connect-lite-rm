#pragma once
#define NOMINMAX
#include <windows.h>
#include <shlobj.h>
#include <string>
#include <vector>
#include <memory>

// Each user has their own standalone client. Never launch a relative command
// or a client from a different profile.
inline std::wstring client_path() {
    PWSTR raw{};
    if (FAILED(SHGetKnownFolderPath(FOLDERID_LocalAppData, 0, nullptr, &raw))) return {};
    std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> folder(raw, CoTaskMemFree);
    return std::wstring(folder.get()) + L"\\Programs\\MiConnectLite\\MiConnectLite.exe";
}

inline HRESULT stage_files(const std::vector<std::wstring>& paths) {
    const auto exe = client_path();
    if (exe.empty() || paths.empty()) return E_INVALIDARG;
    std::wstring args = L"\"" + exe + L"\" --send-to";
    for (const auto& path : paths) {
        if (path.empty() || path.find(L'"') != std::wstring::npos) return E_INVALIDARG;
        args += L" \"" + path;
        if (path.back() == L'\\') args += L"\\";
        args += L"\"";
        if (args.size() >= 32767) return HRESULT_FROM_WIN32(ERROR_BUFFER_OVERFLOW);
    }
    STARTUPINFOW startup{sizeof(startup)};
    PROCESS_INFORMATION child{};
    const auto dir = exe.substr(0, exe.rfind(L'\\'));
    if (!CreateProcessW(exe.c_str(),args.data(),nullptr,nullptr,FALSE,0,nullptr,
                        dir.c_str(),&startup,&child)) return HRESULT_FROM_WIN32(GetLastError());
    CloseHandle(child.hThread);
    CloseHandle(child.hProcess);
    return S_OK;
}
