/* <search.h>: POSIX.1-2024 search tables and trees. */
#ifndef __BREENIX_SEARCH_H
#define __BREENIX_SEARCH_H
#include <__breenix/features.h>
#if __BREENIX_POSIX
#define __need_size_t
#include <stddef.h>

typedef struct entry {
    char *key;
    void *data;
} ENTRY;

typedef enum { FIND, ENTER } ACTION;
typedef enum { preorder, postorder, endorder, leaf } VISIT;
typedef void posix_tnode;

__BREENIX_BEGIN_DECLS
int hcreate(size_t);
void hdestroy(void);
ENTRY *hsearch(ENTRY, ACTION);
void insque(void *, void *);
void *lfind(const void *, const void *, size_t *, size_t, int (*)(const void *, const void *));
void *lsearch(const void *, void *, size_t *, size_t, int (*)(const void *, const void *));
void remque(void *);
void *tdelete(const void *__BREENIX_RESTRICT, posix_tnode **__BREENIX_RESTRICT, int (*)(const void *, const void *));
posix_tnode *tfind(const void *, posix_tnode *const *, int (*)(const void *, const void *));
posix_tnode *tsearch(const void *, posix_tnode **, int (*)(const void *, const void *));
void twalk(const posix_tnode *, void (*)(const posix_tnode *, VISIT, int));
__BREENIX_END_DECLS
#endif /* __BREENIX_POSIX */
#endif
