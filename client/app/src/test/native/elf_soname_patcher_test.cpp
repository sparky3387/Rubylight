// ANB-09 regression tests for elf_soname_patch(): failure paths, real ELF patching, and FD leaks.
#include <cassert>
#include <cstdio>
#include <cstdlib>
#include <dirent.h>
#include <fcntl.h>
#include <string>
#include <unistd.h>
#include <vector>

#include "elf_soname_patcher.h"

namespace {
int countOpenFds() {
    DIR* dir = opendir("/proc/self/fd");
    assert(dir != nullptr);
    int count = 0;
    while (readdir(dir) != nullptr) {
        count++;
    }
    closedir(dir);
    return count;
}

bool containsBytes(const std::string& haystack, const char* needle) {
    return haystack.find(needle) != std::string::npos;
}
}  // namespace

int main(int argc, char** argv) {
    assert(argc >= 2 && "usage: elf_soname_patcher_test <sample-shared-lib>");
    const char* sampleLib = argv[1];

    char outTemplate[] = "/tmp/elf_soname_patcher_test_XXXXXX";
    int outFd = mkstemp(outTemplate);
    assert(outFd >= 0);
    unlink(outTemplate);

    // Invalid inputs must return false cleanly without leaking descriptors or touching bad maps.
    assert(!elf_soname_patch(nullptr, outFd, "001"));
    assert(!elf_soname_patch(sampleLib, -1, "001"));
    assert(!elf_soname_patch(sampleLib, outFd, nullptr));
    assert(!elf_soname_patch("/nonexistent/libmissing_anb09.so", outFd, "001"));

    // Empty file must fail st_size <= 0 check cleanly.
    char emptyPath[] = "/tmp/elf_soname_patcher_empty_XXXXXX";
    int emptyFd = mkstemp(emptyPath);
    assert(emptyFd >= 0);
    close(emptyFd);
    assert(!elf_soname_patch(emptyPath, outFd, "001"));
    unlink(emptyPath);

    // Real shared object with DT_SONAME ("libanb09sample.so") patches cleanly without FD/mmap leaks.
    const int baseFds = countOpenFds();
    for (int i = 0; i < 16; i++) {
        assert(lseek(outFd, 0, SEEK_SET) == 0);
        assert(elf_soname_patch(sampleLib, outFd, "007"));
    }
    assert(countOpenFds() == baseFds);

    const off_t size = lseek(outFd, 0, SEEK_END);
    assert(size > 0);
    std::string patched(static_cast<size_t>(size), '\0');
    assert(lseek(outFd, 0, SEEK_SET) == 0);
    ssize_t n = read(outFd, &patched[0], patched.size());
    assert(n == size);
    assert(containsBytes(patched, "007"));

    close(outFd);
    return 0;
}
