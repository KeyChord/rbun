#include "root.h"

#if OS(DARWIN) && USE(BUN_MIMALLOC) && !ASAN_ENABLED

#define BUN_WHOLE_PROCESS __attribute__((used, visibility("default")))
// Not inlined, so that the return address is the caller's.
#define BUN_OPERATOR_NEW BUN_WHOLE_PROCESS NEVER_INLINE void*
// [rbun patch] always false in a library, which does not export these operators:
// libc++.1.dylib has to be able to release what they allocate.
#define BUN_CALLED_FROM_EXECUTABLE false

BUN_OPERATOR_NEW operator new(size_t size)
{
    if (BUN_CALLED_FROM_EXECUTABLE) [[likely]]
        return mi_new(size);
    void* block = malloc_zone_malloc(malloc_default_zone(), size);
    return block ? block : mi_new(size);
}

#undef BUN_CALLED_FROM_EXECUTABLE

#endif
