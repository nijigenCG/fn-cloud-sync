#include <memory>
#include <cstdlib>
#include <unistd.h>
#include <synohtmlhandler/HtmlHandler.h>

// Keep the original authenticated renderer, but select the single application.
// Nginx preserves launchApp in the request and the browser URL. The renderer
// also reads REWRITE_APP as its fallback.
// The build-time config patch enables the vendor's real standalone branch.
int main()
{
    if (chdir("/usr/syno/synoman") != 0) {
        return 1;
    }
    constexpr const char* application = "SYNO.SDS.DSCloudSync.Instance";
    if (setenv("REWRITE_APP", application, 1) != 0) {
        return 1;
    }
    WebMan request;
    SYNO::SDS::HtmlHandlerV2 page(request);
    page.PrintHtml();
}
