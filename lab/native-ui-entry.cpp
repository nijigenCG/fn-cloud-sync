#include <memory>
#include <unistd.h>
#include <synohtmlhandler/HtmlHandler.h>

// Experimental entry using the vendor's session-aware page renderer.
int main()
{
    if (chdir("/usr/syno/synoman") != 0) {
        return 1;
    }
    WebMan request;
    SYNO::SDS::HtmlHandlerV2 page(request);
    page.PrintHtml();
}
