#include <fcntl.h>
#include <synocore/bdb.h>

extern "C" PSYNOBDB SLIBCBdbOpen(const char *, int, BOOL);
extern "C" int SLIBCBdbClose(PSYNOBDB);

int main()
{
    auto database = SLIBCBdbOpen("/usr/syno/etc/synoshare.db", O_CREAT | O_RDWR, FALSE);
    return database ? SLIBCBdbClose(database) : 1;
}
