/* Linux signals under the Open Runtime (make test-system): handlers with siginfo
 * on an alternate stack, masks and pending signals, SIGSEGV and SIGILL taken by
 * handlers, a thread interrupted while it runs in user code (its floating-point
 * registers, condition flags and x16/x17 kept), SA_RESTART against EINTR,
 * alarm, interval and POSIX timers, sigqueue, sigtimedwait. */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t usr1, usr2, alrm, timer_hits, info_ok, on_alt;
static volatile void *fault_addr, *timer_value;
static volatile int fault_code;
static sigjmp_buf jump;
static char altstack[16384];

static void on_usr1(int sig, siginfo_t *si, void *uc) {
    (void)uc;
    usr1++;
    if (sig == SIGUSR1 && si->si_signo == SIGUSR1 && si->si_pid == getpid()) info_ok = 1;
    char here;
    on_alt = &here >= altstack && &here < altstack + sizeof altstack;
    /* Destroys what flags_step has live. */
    __asm__ volatile("mov x16, xzr\n\tmov x17, xzr\n\tcmp xzr, xzr" ::: "x16", "x17", "cc");
}
static void on_usr2(int sig) {
    /* Uses the floating-point registers the interrupted code had live. */
    volatile double x = sig;
    for (int i = 0; i < 64; i++) x = x * 1.5 + 0.25;
    usr2++;
}
static void on_segv(int sig, siginfo_t *si, void *uc) { (void)sig; (void)uc; fault_addr = si->si_addr; fault_code = si->si_code; siglongjmp(jump, 1); }
static void on_ill(int sig) { (void)sig; siglongjmp(jump, 2); }
static void on_alrm(int sig) { (void)sig; alrm++; }
static void on_timer(int sig, siginfo_t *si, void *uc) { (void)sig; (void)uc; if (si->si_code == SI_TIMER) timer_hits++, timer_value = si->si_value.sival_ptr; }

/* Spins with no system call until `*until` is set (only asynchronous delivery
 * reaches it) or for `*steps`: the same code, so the same bits, both times. */
__attribute__((noinline)) static double spin(const volatile sig_atomic_t *until, unsigned long *steps) {
    double acc = 0.5;
    unsigned long n = 0;
    while (!*until && n < *steps) {
        acc = acc * 1.0000001 + 1e-9;
        n++;
    }
    *steps = n;
    return acc;
}
static unsigned long spun = -1ul;
static void *spinner(void *arg) {
    *(double *)arg = spin(&usr2, &spun);
    return 0;
}

/* The condition flags, x16 and x17 live across eight instructions while signals arrive. */
static volatile int stop;
#define MIX "eor x16, x16, x17, ror #7\n\teor x17, x17, x16, ror #13\n\t"
__attribute__((noinline)) static unsigned long flags_step(unsigned long a) {
    unsigned long r;
    __asm__ volatile("mov x16, %1\n\tmvn x17, %1\n\tcmp %2, #0x80\n\t" MIX MIX MIX MIX "csel %0, x16, x17, lo"
                     : "=r"(r) : "r"(a), "r"(a & 0xff) : "x16", "x17", "cc");
    return r;
}
static unsigned long reference_step(unsigned long a) {
    unsigned long p = a, q = ~a;
    for (int k = 0; k < 4; k++) {
        p ^= q >> 7 | q << 57;
        q ^= p >> 13 | p << 51;
    }
    return (a & 0xff) < 0x80 ? p : q;
}
static unsigned long flags_iterations, flags_sum;
static void *flags_worker(void *arg) {
    (void)arg;
    unsigned long sum = 0, i = 0;
    while (!stop) sum += flags_step(i++ * 0x9e3779b97f4a7c15ul);
    flags_iterations = i;
    flags_sum = sum;
    return 0;
}

static int pfd[2];
static volatile long got;
static volatile int got_errno;
static void *reader(void *arg) {
    (void)arg;
    char c;
    got = read(pfd[0], &c, 1);
    got_errno = errno;
    return 0;
}
static void interrupted_read(int restart) {
    struct sigaction sa = {0};
    sa.sa_handler = on_usr2;
    sa.sa_flags = restart ? SA_RESTART : 0;
    sigaction(SIGUSR2, &sa, 0);
    got_errno = 0;
    pipe(pfd);
    pthread_t t;
    pthread_create(&t, 0, reader, 0);
    usleep(30000);
    pthread_kill(t, SIGUSR2);
    usleep(30000);
    write(pfd[1], "x", 1);
    pthread_join(t, 0);
    close(pfd[0]);
    close(pfd[1]);
}

__attribute__((noinline)) static void poke(volatile int *p) { *p = 6; }

int main(void) {
    struct sigaction sa = {0};
    stack_t ss = {.ss_sp = altstack, .ss_size = sizeof altstack};
    sigaltstack(&ss, 0);
    sa.sa_sigaction = on_usr1;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigaction(SIGUSR1, &sa, 0);
    raise(SIGUSR1);
    kill(getpid(), SIGUSR1);
    printf("csig: usr1 %d info %d altstack %d\n", usr1, info_ok, on_alt);

    sigset_t set, old, pend;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    sigprocmask(SIG_BLOCK, &set, &old);
    raise(SIGUSR1);
    sigpending(&pend);
    int before = usr1, pending = sigismember(&pend, SIGUSR1);
    sigprocmask(SIG_SETMASK, &old, 0);
    printf("csig: blocked %d pending %d unblocked %d\n", before, pending, usr1);

    sa.sa_sigaction = on_segv;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, 0);
    if (!sigsetjmp(jump, 1)) *(volatile int *)16 = 1;
    printf("csig: SIGSEGV at %p code %d\n", fault_addr, fault_code);
    /* A constant: the page is read-only, so the write faults with SEGV_ACCERR. */
    if (!sigsetjmp(jump, 1)) poke((volatile int *)&"constant"[0]);
    printf("csig: write to a constant code %d\n", fault_code);

    signal(SIGILL, on_ill);
    int ill = sigsetjmp(jump, 1);
    if (!ill) __asm__ volatile("udf #0");
    printf("csig: SIGILL %d\n", ill == 2);

    double result = 0, undisturbed;
    pthread_t t;
    signal(SIGUSR2, on_usr2);
    pthread_create(&t, 0, spinner, &result);
    usleep(30000);
    pthread_kill(t, SIGUSR2);
    pthread_join(t, 0);
    static const volatile sig_atomic_t never;
    undisturbed = spin(&never, &spun);
    printf("csig: spinner interrupted %d fp %s\n", usr2 > 0 && spun > 0, !memcmp(&result, &undisturbed, sizeof result) ? "kept" : "lost");

    sa.sa_sigaction = on_usr1;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR1, &sa, 0);
    pthread_create(&t, 0, flags_worker, 0);
    int sent = 0;
    for (; sent < 2000; sent++) {
        pthread_kill(t, SIGUSR1);
        if (sent % 16 == 0) usleep(200);
    }
    usleep(20000);
    stop = 1;
    pthread_join(t, 0);
    unsigned long expect = 0;
    for (unsigned long i = 0; i < flags_iterations; i++) expect += reference_step(i * 0x9e3779b97f4a7c15ul);
    printf("csig: flags and x16/x17 under %d signals %s\n", sent, expect == flags_sum && flags_iterations ? "kept" : "lost");

    interrupted_read(1);
    long restarted = got;
    interrupted_read(0);
    printf("csig: SA_RESTART read %ld, without %ld %s\n", restarted, got, got_errno == EINTR ? "EINTR" : "?");

    signal(SIGALRM, on_alrm);
    alarm(1);
    pause();
    printf("csig: alarm %d\n", alrm);
    struct itimerval it = {{0, 20000}, {0, 20000}};
    alrm = 0;
    setitimer(ITIMER_REAL, &it, 0);
    while (alrm < 5) pause();
    struct itimerval was;
    getitimer(ITIMER_REAL, &was);
    memset(&it, 0, sizeof it);
    setitimer(ITIMER_REAL, &it, 0);
    printf("csig: interval timer %d reads back %d\n", alrm >= 5,
           was.it_interval.tv_sec == 0 && was.it_interval.tv_usec == 20000 && was.it_value.tv_sec == 0 && was.it_value.tv_usec <= 20000);

    timer_t tm;
    struct sigevent ev = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGRTMIN + 1, .sigev_value.sival_ptr = &tm};
    sa.sa_sigaction = on_timer;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGRTMIN + 1, &sa, 0);
    timer_create(CLOCK_MONOTONIC, &ev, &tm);
    struct itimerspec its = {{0, 10000000}, {0, 10000000}};
    timer_settime(tm, 0, &its, 0);
    while (timer_hits < 3) pause();
    timer_delete(tm);
    printf("csig: posix timer %d value %s\n", timer_hits >= 3, timer_value == &tm ? "kept" : "lost");

    sigprocmask(SIG_BLOCK, &set, 0);
    siginfo_t si;
    sigqueue(getpid(), SIGUSR1, (union sigval){.sival_ptr = &si});
    sigwaitinfo(&set, &si);
    printf("csig: sigqueue code %d value %s\n", si.si_code, si.si_value.sival_ptr == &si && si.si_pid == getpid() ? "kept" : "lost");
    kill(getpid(), SIGUSR1);
    int s = sigtimedwait(&set, &si, &(struct timespec){1, 0});
    int to = sigtimedwait(&set, &si, &(struct timespec){0, 10000000});
    printf("csig: sigtimedwait %d then %d %s\n", s, to, errno == EAGAIN ? "EAGAIN" : "?");
    printf("csig done\n");
    return 0;
}
