// SPDX-License-Identifier: BSD-2-Clause
// Copyright © 2021 Billy Laws

#include <initializer_list>
#include <cstdint>
#include <errno.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
#include <link.h>
#include <elf.h>
#include "elf_soname_patcher.h"

#include <cerrno>

namespace {
struct MappedLibGuard {
    uint8_t *ptr = nullptr;
    size_t size = 0;
    ~MappedLibGuard() {
        if (ptr && ptr != MAP_FAILED && size > 0)
            munmap(ptr, size);
    }
};

struct FdGuard {
    int fd = -1;
    ~FdGuard() {
        if (fd >= 0)
            close(fd);
    }
};
}  // namespace

bool elf_soname_patch(const char *libPath, int targetFd, const char *sonamePatch) {
    if (!libPath || targetFd < 0 || !sonamePatch)
        return false;

    struct stat libStat{};
    if (stat(libPath, &libStat) || libStat.st_size <= 0)
        return false;

    if (ftruncate(targetFd, libStat.st_size) == -1)
        return false;

    // Map the memory so we can read our elf into it
    auto mappedLib{reinterpret_cast<uint8_t *>(mmap(nullptr, libStat.st_size, PROT_READ | PROT_WRITE, MAP_SHARED, targetFd, 0))};
    if (mappedLib == MAP_FAILED)
        return false;
    MappedLibGuard mappedGuard{mappedLib, static_cast<size_t>(libStat.st_size)};

    int libFd{open(libPath, O_RDONLY | O_CLOEXEC)};
    if (libFd < 0)
        return false;
    FdGuard fdGuard{libFd};

    // Read lib elf into target file
    size_t totalRead{0};
    const auto fileSize{static_cast<size_t>(libStat.st_size)};
    while (totalRead < fileSize) {
        ssize_t n{read(libFd, mappedLib + totalRead, fileSize - totalRead)};
        if (n < 0) {
            if (errno == EINTR)
                continue;
            return false;
        }
        if (n == 0)
            return false;
        totalRead += static_cast<size_t>(n);
    }

    // No longer needed
    close(libFd);
    fdGuard.fd = -1;

    auto eHdr{reinterpret_cast<ElfW(Ehdr) *>(mappedLib)};
    auto sHdrEntries{reinterpret_cast<ElfW(Shdr) *>(mappedLib + eHdr->e_shoff)};

    // Iterate over section headers to find the .dynamic section
    for (ElfW(Half) i{}; i < eHdr->e_shnum; i++) {
        auto &sHdr{sHdrEntries[i]};
        if (sHdr.sh_type == SHT_DYNAMIC) {
            auto strTab{reinterpret_cast<char *>(mappedLib + sHdrEntries[sHdr.sh_link].sh_offset)};
            auto dynHdrEntries{reinterpret_cast<ElfW(Dyn) *>(mappedLib + sHdr.sh_offset)};

            // Iterate over .dynamic entries to find DT_SONAME
            for (ElfW(Xword) k{}; k < (sHdr.sh_size / sHdr.sh_entsize); k++) {
                auto &dynHdrEntry{dynHdrEntries[k]};
                if (dynHdrEntry.d_tag == DT_SONAME) {
                    char *soname{strTab + dynHdrEntry.d_un.d_val};

                    // Partially replace the old soname with the soname patch
                    size_t charIdx{};
                    for (; soname[charIdx] != 0 && sonamePatch[charIdx] != 0; charIdx++)
                        soname[charIdx] = sonamePatch[charIdx];

                    return true;
                }
            }
        }
    }

    return false;
}
