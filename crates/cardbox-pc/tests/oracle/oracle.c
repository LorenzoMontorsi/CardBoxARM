// Runs single x86-64 instructions on the real thing (or on Rosetta) and
// writes down what they do. Input and output are arrays of `struct record`.
//   clang -arch x86_64 -O1 -o oracle oracle.c && ./oracle in out
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

#define BASE 0x200000000ull
#define DATA (BASE + 0x800)
#define CODE (BASE + 0x2000)

struct record {
    uint64_t regs[16], flags;
    uint8_t code[32];
    uint64_t fault;
    uint8_t fx[512];
    uint8_t mem[256];
};

__attribute__((aligned(16))) struct record S;
uint64_t host_sp;
uint64_t entry = CODE;
void leave(void);

__attribute__((naked)) void enter(void) {
    __asm__(
        "push %rbx\n push %rbp\n push %r12\n push %r13\n push %r14\n push %r15\n"
        "mov %rsp, _host_sp(%rip)\n"
        "fxrstor64 _S+176(%rip)\n"
        // Rosetta keeps MMX apart from the x87: these go one by one.
        "cmpq $0, _S+168(%rip)\n je 1f\n"
        "movq _S+208(%rip), %mm0\n"
        "movq _S+224(%rip), %mm1\n"
        "movq _S+240(%rip), %mm2\n"
        "movq _S+256(%rip), %mm3\n"
        "movq _S+272(%rip), %mm4\n"
        "movq _S+288(%rip), %mm5\n"
        "movq _S+304(%rip), %mm6\n"
        "movq _S+320(%rip), %mm7\n"
        "1: pushq _S+128(%rip)\n popfq\n"
        "mov _S+0(%rip), %rax\n mov _S+8(%rip), %rcx\n mov _S+16(%rip), %rdx\n"
        "mov _S+24(%rip), %rbx\n mov _S+40(%rip), %rbp\n mov _S+48(%rip), %rsi\n"
        "mov _S+56(%rip), %rdi\n mov _S+64(%rip), %r8\n mov _S+72(%rip), %r9\n"
        "mov _S+80(%rip), %r10\n mov _S+88(%rip), %r11\n mov _S+96(%rip), %r12\n"
        "mov _S+104(%rip), %r13\n mov _S+112(%rip), %r14\n mov _S+120(%rip), %r15\n"
        "mov _S+32(%rip), %rsp\n"
        "jmp *_entry(%rip)\n"
        ".globl _leave\n_leave:\n"
        "mov %rax, _S+0(%rip)\n mov %rcx, _S+8(%rip)\n mov %rdx, _S+16(%rip)\n"
        "mov %rbx, _S+24(%rip)\n mov %rsp, _S+32(%rip)\n mov %rbp, _S+40(%rip)\n"
        "mov %rsi, _S+48(%rip)\n mov %rdi, _S+56(%rip)\n mov %r8, _S+64(%rip)\n"
        "mov %r9, _S+72(%rip)\n mov %r10, _S+80(%rip)\n mov %r11, _S+88(%rip)\n"
        "mov %r12, _S+96(%rip)\n mov %r13, _S+104(%rip)\n mov %r14, _S+112(%rip)\n"
        "mov %r15, _S+120(%rip)\n"
        "mov _host_sp(%rip), %rsp\n"
        "pushfq\n popq _S+128(%rip)\n"
        "fxsave64 _S+176(%rip)\n"
        "cmpq $0, _S+168(%rip)\n je 2f\n"
        "movq %mm0, _S+208(%rip)\n"
        "movq %mm1, _S+224(%rip)\n"
        "movq %mm2, _S+240(%rip)\n"
        "movq %mm3, _S+256(%rip)\n"
        "movq %mm4, _S+272(%rip)\n"
        "movq %mm5, _S+288(%rip)\n"
        "movq %mm6, _S+304(%rip)\n"
        "movq %mm7, _S+320(%rip)\n"
        "emms\n 2:\n"
        "cld\n fninit\n"
        "pop %r15\n pop %r14\n pop %r13\n pop %r12\n pop %rbp\n pop %rbx\n ret\n");
}

static sigjmp_buf back;
static void on_signal(int sig) { siglongjmp(back, sig); }

int main(int argc, char **argv) {
    uint8_t *m = mmap((void *)BASE, 0x4000, PROT_READ | PROT_WRITE | PROT_EXEC,
                      MAP_PRIVATE | MAP_ANON | MAP_FIXED, -1, 0);
    FILE *in = fopen(argv[1], "rb"), *out = fopen(argv[2], "wb");
    if (argc < 3 || m != (uint8_t *)BASE || !in || !out) return 1;
    static uint8_t stack[65536];
    stack_t ss = {.ss_sp = stack, .ss_size = sizeof stack};
    sigaltstack(&ss, 0);
    struct sigaction sa = {.sa_handler = on_signal, .sa_flags = SA_ONSTACK};
    int sigs[] = {SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP};
    for (int i = 0; i < 5; i++) sigaction(sigs[i], &sa, 0);
    while (fread(&S, sizeof S, 1, in) == 1) {
        struct record before = S;
        memcpy(m + 0x800, S.mem, 256);
        // The instruction, padded with NOPs, then a jump back.
        uint8_t code[46];
        memcpy(code, S.code, 32);
        memcpy(code + 32, "\xff\x25\0\0\0\0", 6);
        uint64_t to = (uint64_t)leave;
        memcpy(code + 38, &to, 8);
        munmap(m + 0x2000, 0x1000);
        mmap(m + 0x2000, 0x1000, PROT_READ | PROT_WRITE | PROT_EXEC,
             MAP_PRIVATE | MAP_ANON | MAP_FIXED, -1, 0);
        memcpy(m + 0x2000, code, sizeof code);
        int sig = sigsetjmp(back, 1);
        if (!sig) {
            enter();
            S.fault = 0;
        } else {
            S = before;
            S.fault = sig;
        }
        memcpy(S.mem, m + 0x800, 256);
        fwrite(&S, sizeof S, 1, out);
    }
    return fclose(out);
}
