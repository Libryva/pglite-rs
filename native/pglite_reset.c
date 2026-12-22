#include "pglite_native.h"

#include <fcntl.h>
#include <stdlib.h>
#include <setjmp.h>
#include <unistd.h>

#ifdef _WIN32
#define sigjmp_buf jmp_buf
#define sigsetjmp(env, savesigs) setjmp(env)
#endif

#define PGL_TRAMP_MAX 8
extern sigjmp_buf pgl_tramp[PGL_TRAMP_MAX];
extern int	pgl_tramp_top;

extern int	postmaster_alive_fds[2];
extern bool IsUnderPostmaster;
extern bool IsPostmasterEnvironment;
extern int	whereToSendOutput;
extern void *MyProcPort;
extern void *UsedShmemSegAddr;
extern void pgl_shmem_reset(void);
extern void pgl_fd_reset(void);
extern void pgl_xlog_fd_reset(void);

void
pgl_native_setup(void)
{
#ifndef _WIN32
	if (postmaster_alive_fds[0] == -1)
	{
		if (pipe(postmaster_alive_fds) == 0)
		{
			int flags = fcntl(postmaster_alive_fds[0], F_GETFL, 0);
			if (flags >= 0)
				(void) fcntl(postmaster_alive_fds[0], F_SETFL, flags | O_NONBLOCK);
		}
		else
		{
			postmaster_alive_fds[0] = -1;
			postmaster_alive_fds[1] = -1;
		}
	}
#endif
}

void
pgl_native_reset(void)
{
#ifndef _WIN32
	if (postmaster_alive_fds[0] >= 0)
	{
		close(postmaster_alive_fds[0]);
		postmaster_alive_fds[0] = -1;
	}
	if (postmaster_alive_fds[1] >= 0)
	{
		close(postmaster_alive_fds[1]);
		postmaster_alive_fds[1] = -1;
	}
#endif
	pgl_tramp_top = -1;
	IsUnderPostmaster = false;
	IsPostmasterEnvironment = false;
	whereToSendOutput = 1;
	MyProcPort = NULL;
	UsedShmemSegAddr = NULL;
	pgl_shmem_reset();
	pgl_fd_reset();
	pgl_xlog_fd_reset();
}

/*
 * Trampoline entries for the boot stages that run outside backend_main:
 * any ereport that rethrows to the top level (for example a failed pq_init
 * or an unusable HBA file) must unwind into pgl_native_call's frame and
 * come back as a status code instead of calling the real exit() and
 * killing the host process.
 */
int
pgl_start_entry(int argc, char **argv)
{
	(void) argc;
	(void) argv;
	pgl_startPGlite();
	return 0;
}

int
pgl_process_startup_entry(int argc, char **argv)
{
	(void) argc;
	(void) argv;
	return pgl_process_startup_packet((struct Port *) MyProcPort, true, true);
}

int
pgl_native_pump(void)
{
	int			jumped;

	if (pgl_tramp_top + 1 >= PGL_TRAMP_MAX)
		return -2;
	pgl_tramp_top++;
	jumped = sigsetjmp(pgl_tramp[pgl_tramp_top], 1);
	if (jumped != 0)
	{
		pgl_tramp_top--;
		return jumped - 1;
	}
	PostgresMainLoopOnce();
	pgl_tramp_top--;
	return -1;
}
