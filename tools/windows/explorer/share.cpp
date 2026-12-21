#include "launch.h"
#include <winrt/Windows.ApplicationModel.h>
#include <winrt/Windows.ApplicationModel.Activation.h>
#include <winrt/Windows.ApplicationModel.DataTransfer.h>
#include <winrt/Windows.ApplicationModel.DataTransfer.ShareTarget.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Storage.h>
using namespace winrt;
using namespace Windows::ApplicationModel;

int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR, int) {
    init_apartment(apartment_type::multi_threaded);
    DataTransfer::ShareTarget::ShareOperation operation{nullptr};
    try {
        auto args = AppInstance::GetActivatedEventArgs().try_as<Activation::ShareTargetActivatedEventArgs>();
        if (!args) return 1;
        operation = args.ShareOperation();
        operation.ReportStarted();
        auto items = operation.Data().GetStorageItemsAsync().get();
        std::vector<std::wstring> paths;
        for (const auto& item : items) {
            auto path = item.Path();
            if (path.empty()) throw hresult_invalid_argument();
            paths.emplace_back(path.c_str());
        }
        operation.ReportDataRetrieved();
        check_hresult(stage_files(paths));
        operation.ReportCompleted();
        return 0;
    } catch (...) {
        if (operation) {
            try { operation.ReportError(L"无法交给 MiConnectLite。请检查桌面多设备版的位置，或分批选择本地文件。"); }
            catch (...) {}
        }
        return 1;
    }
}
