/* Breenix process-control extension. ISO C17/POSIX.1-2024 do not specify
 * these operations. SET_CHILD_SUBREAPER takes an int (nonzero enables), and
 * GET_CHILD_SUBREAPER takes an int * receiving 0 or 1. The setting survives
 * exec and is not inherited by fork.
 * Request IDs are our reserved "BR" namespace (ASCII B=0x42, R=0x52 in the
 * implementation's execution character set), followed by an ordinal.
 * PR_SET_DUMPABLE takes a long of 0 or 1, and PR_GET_DUMPABLE returns it.
 * PR_SET_PDEATHSIG takes a signal as a long, and PR_GET_PDEATHSIG an int *; these
 * have the numbers prctl(2) publishes. So do PR_SET_NAME, which takes a const char *,
 * and PR_GET_NAME, whose char * receives 16 bytes: the calling thread's name.
 * The requests about capabilities, no_new_privs, and seccomp keep the numbers
 * and the long arguments prctl(2) publishes; PR_SET_SECCOMP's second one is
 * a struct sock_fprog *. Other requests return ENOSYS. */
#ifndef _SYS_PRCTL_H
#define _SYS_PRCTL_H

#include <__breenix/features.h>

#define PR_SET_CHILD_SUBREAPER 0x42520007
#define PR_GET_CHILD_SUBREAPER 0x42520008

#define PR_SET_PDEATHSIG 1
#define PR_GET_PDEATHSIG 2
#define PR_GET_DUMPABLE 3
#define PR_SET_DUMPABLE 4
#define PR_GET_KEEPCAPS 7
#define PR_SET_KEEPCAPS 8
#define PR_SET_NAME 15
#define PR_GET_NAME 16
#define PR_GET_SECCOMP 21
#define PR_SET_SECCOMP 22
#define PR_CAPBSET_READ 23
#define PR_CAPBSET_DROP 24
#define PR_GET_SECUREBITS 27
#define PR_SET_SECUREBITS 28
#define PR_SET_NO_NEW_PRIVS 38
#define PR_GET_NO_NEW_PRIVS 39
#define PR_CAP_AMBIENT 47
#define PR_CAP_AMBIENT_IS_SET 1L
#define PR_CAP_AMBIENT_RAISE 2L
#define PR_CAP_AMBIENT_LOWER 3L
#define PR_CAP_AMBIENT_CLEAR_ALL 4L

__BREENIX_BEGIN_DECLS

int prctl(int, ...);

__BREENIX_END_DECLS

#endif
