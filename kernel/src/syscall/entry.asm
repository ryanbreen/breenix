; Syscall entry and exit routines for x86_64
; Uses NASM syntax

; CRITICAL: Place syscall entry code in dedicated section that stays mapped
; This ensures the code is accessible after CR3 switches to process page tables
section .text.entry

global syscall_entry
global syscall_instruction_entry
global syscall_return_to_userspace

; External Rust functions
extern rust_syscall_handler
extern check_need_resched_and_switch
extern trace_iretq_to_ring3

 ; SYSCALL does not switch stacks. FMASK clears IF/DF before this entry.
; Only RCX/R11 are clobbered, as specified by the Linux x86-64 ABI.
syscall_instruction_entry:
    swapgs
    mov [gs:40], rsp
    mov rsp, [gs:16]
    push qword 0x2b
    push qword [gs:40]
    push r11
    push qword 0x33
    push rcx
    jmp syscall_save_registers

; Syscall entry point from INT 0x80
; This is called when userspace executes INT 0x80
; On entry:
;   - CPU has already switched to kernel stack (TSS.RSP0)
;   - CPU has pushed: SS, RSP, RFLAGS, CS, RIP
;   - Interrupts should be disabled by interrupt gate, but we ensure it explicitly
;   - We're in Ring 0
syscall_entry:
    ; CRITICAL: Disable interrupts BEFORE saving any registers
    ; This prevents race condition where timer interrupt fires during register save
    ; at 1000 Hz, causing register corruption (RDI corruption bug)
    ; Even though INT 0x80 is an interrupt gate (IF cleared by CPU), we ensure
    ; atomicity by explicitly disabling interrupts for the entire register save sequence
    cli

    ; INT 0x80 has already switched stacks via TSS.RSP0.
    swapgs
syscall_save_registers:
    ; Save all general purpose registers in SavedRegisters order
    ; Must match timer interrupt order: rax first, r15 last
    push rax    ; syscall number (pushed first, at RSP+14*8)
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15    ; pushed last, at RSP+0

    ; Clear direction flag for string operations
    cld

    ; A system call begins with no return window open on this CPU. The window
    ; is the top bit of the per-CPU context count (arch_impl/context_count.rs).
    ; Interrupts are masked, and only this CPU writes its count.
    and dword [gs:32], 0x7fffffff

    ; CRITICAL: Save the process CR3 BEFORE switching to kernel CR3
    ; This allows us to restore it on exit if no context switch happens
    ; Save process CR3 to per-CPU data at gs:[80] (SAVED_PROCESS_CR3_OFFSET)
    mov rax, cr3                       ; Read current (process) CR3
    mov qword [gs:80], rax             ; Save to per-CPU saved_process_cr3

    ; NOTE: We intentionally do NOT switch CR3 on syscall entry anymore.
    ; Process page tables have all kernel mappings copied from the master PML4,
    ; so kernel code can run with the process's page table active.
    ; This allows copy_from_user/copy_to_user to access userspace memory directly.
    ;
    ; The old CR3-switch code is kept for reference but disabled:
    ; mov rax, qword [gs:72]             ; Read kernel CR3 from per-CPU data
    ; test rax, rax                      ; Check if kernel_cr3 is set
    ; jz .skip_cr3_switch                ; If not set, skip (early boot fallback)
    ; mov cr3, rax                       ; Switch to kernel page table
    ; .skip_cr3_switch:

    ; Call the Rust syscall handler
    ; Pass pointer to saved registers as argument
    mov rdi, rsp
    call rust_syscall_handler

    ; NOTE: The Rust handler already set frame.rax (at RSP+112) to the return value
    ; via frame.set_return_value(). RAX register contains garbage after the call
    ; (since the function returns void), but the stack has the correct value.
    ; The pop at line ~155 will restore the correct value to RAX.
    ;
    ; CRITICAL: DO NOT write RAX to the stack here! The previous code did:
    ;   mov qword [rsp + 112], rax
    ; This OVERWROTE the correct return value with garbage, causing syscall
    ; return values to be corrupted (e.g., clock_gettime returning 90 instead of 0).

    ; NOTE: We stay in kernel GS mode until just before iretq
    ; All kernel functions (scheduling, page table, tracing) need kernel GS

    ; CRITICAL: Disable interrupts BEFORE restoring registers
    ; At this point, the interrupt frame has CS=0x33 (userspace) because we're
    ; returning from syscall, but registers still contain kernel data. If timer
    ; fires now, it would see from_userspace=true and save corrupted registers.
    cli

    ; Reschedule before returning to userspace when this CPU's resched_wanted
    ; (gs:36) is set: a quantum that expired during the syscall, sched_yield,
    ; exit. A tick taken inside the syscall cannot switch (preemption is
    ; disabled there), so without this a thread that spends its time in
    ; syscalls is preempted only by a tick that happens to land in user mode.
    ; This is safe because:
    ; 1. cli was executed above, so no timer interrupt can fire
    ; 2. the stack holds this thread's complete user context: the registers
    ;    pushed at entry, with the return value the handler stored in RAX,
    ;    and the user IRET frame
    cmp byte [gs:36], 0
    je .syscall_return_to_user
    push rax                  ; Save syscall return value
    sub rsp, 8                ; Keep RSP 16-byte aligned at the call (SysV ABI)
    lea rdi, [rsp + 16]       ; Pass pointer to saved registers (past rax and pad)
    lea rsi, [rsp + 17*8]     ; Pass pointer to interrupt frame
    call check_need_resched_and_switch
    add rsp, 8
    pop rax                   ; Restore syscall return value

    ; A switch installs the next thread's frame. A kernel thread, idle or a
    ; thread blocked inside the kernel resumes in Ring 0: return there as the
    ; timer path does, with kernel GS kept and no user CR3 or SYSRET.
    test qword [rsp + 16*8], 3    ; CS of the (possibly new) frame
    jz .syscall_return_to_kernel

.syscall_return_to_user:
    ; The return window opens: from here the registers are the user's one by
    ; one, and a switch would save them half loaded. Interrupts are masked, but
    ; an NMI or a fault can still come, and its exit must not switch threads.
    or dword [gs:32], 0x80000000

    ; Restore all general purpose registers in reverse push order
    pop r15    ; Last pushed, first popped
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax     ; This gets the syscall return value set by handler

    ; Check if we need to switch page tables before returning to userspace
    ; FIXED: CR3 switching now happens in the scheduler during context switch
    ; No need to switch page tables here - we're already running on the
    ; process's page table since the last context switch
    
    ; We know we're returning to userspace since this is a syscall

    ; CRITICAL: Disable interrupts NOW to prevent race condition
    ; A timer interrupt during trace_iretq_to_ring3() could switch CR3
    ; before we finish, causing page faults when kernel code runs on
    ; process page tables. Must be atomic from here to IRETQ.
    cli

    ; Trace that we're about to return to Ring 3 with full frame info
    ; Save all registers that might be clobbered by the call
    push rax                   ; Save syscall return value (CRITICAL!)
    push rcx
    push rdx
    push rdi
    push rsi
    push r8
    push r9
    push r10
    push r11
    
    ; Pass pointer to IRETQ frame (RIP, CS, RFLAGS, RSP, SS)
    mov rdi, rsp
    add rdi, 72                ; Skip 9 pushed registers (9 * 8 = 72) to point to RIP
    call trace_iretq_to_ring3
    
    ; Restore all registers in reverse order
    pop r11
    pop r10
    pop r9
    pop r8
    pop rsi
    pop rdi
    pop rdx
    pop rcx
    pop rax                    ; Restore syscall return value (CRITICAL!)

    ; Switch back to user GS right before returning to userspace
    ; All kernel work is now done, safe to switch GS
    swapgs

    ; CRITICAL: Check if we need to switch CR3 before IRETQ (syscall return)
    ; The context switcher stores target CR3 in GS:64 (NEXT_CR3_OFFSET)
    ; If non-zero, switch to it and clear the flag
    push rax
    push rdx

    ; CRITICAL: Swap back to kernel GS to read next_cr3
    ; We're currently in user GS mode, but next_cr3 is in kernel GS
    swapgs

    ; The return window closes: no Rust runs on this CPU before the return.
    and dword [gs:32], 0x7fffffff

    ; Read next_cr3 from per-CPU data (GS:64)
    mov rax, qword [gs:64]

    ; Check if CR3 switch is needed (non-zero)
    test rax, rax
    jz .no_cr3_switch_syscall_back_to_user

    ; Interrupts already disabled (CLI before trace function)
    ; Safe to switch CR3 now

    ; CRITICAL FIX: Clear next_cr3 BEFORE switching CR3!
    ; We must do this while kernel page tables are still active,
    ; because after CR3 switch the process page tables may not
    ; have the kernel per-CPU region mapped. Accessing [gs:64]
    ; after CR3 switch would cause a page fault -> triple fault.
    push rdx
    xor rdx, rdx
    mov qword [gs:64], rdx
    pop rdx

    ; NOW safe to switch CR3 to process page table
    ; Kernel per-CPU data already cleared while kernel PT was active
    mov cr3, rax

    ; Swap back to user GS for IRETQ
    swapgs

    jmp .after_cr3_check_syscall

.no_cr3_switch_syscall_back_to_user:
    ; No context switch, but we still need to restore the ORIGINAL process CR3!
    ; We saved it on entry at gs:[80] (SAVED_PROCESS_CR3_OFFSET)
    mov rax, qword [gs:80]             ; Read saved process CR3
    test rax, rax                      ; Check if it was saved (non-zero)
    jz .no_saved_cr3_syscall           ; If 0, skip (shouldn't happen from userspace)

    ; Entry keeps the process CR3 active. Avoid flushing the TLB when
    ; the syscall did not change it; restore only a different root.
    mov rdx, cr3
    cmp rdx, rax
    je .no_saved_cr3_syscall
    mov cr3, rax

.no_saved_cr3_syscall:
    ; Swap back to user GS for IRETQ
    swapgs

.after_cr3_check_syscall:
    pop rdx
    pop rax

    ; Two instructions can leave, and SYSRET is the cheaper one. It reads RCX and
    ; R11 in place of the frame, so it may leave only for the state that the frame
    ; asks for. Each term below is what SYSRET would load, XORed with the frame's
    ; own value, and RAX gathers them: it ends as 0 when they all agree. What
    ; SYSRET loads is in the Operation part of its page in Intel's SDM, volume 2.
    ;
    ; SYSCALL left RIP and RFLAGS in those two registers, so its own return agrees.
    ; One from INT 0x80, or to a frame that exec, a signal, or sigreturn wrote,
    ; agrees only if the registers happen to.
    push rax
    push rdx                       ; the frame's RIP is now at RSP+16
    ; RIP is RCX.
    mov rax, rcx
    xor rax, [rsp + 16]
    ; Ring 0 takes the fault for an RCX that is not canonical. User addresses
    ; have 47 bits, so any bit above them counts as a difference.
    mov rdx, rcx
    shr rdx, 47
    or rax, rdx
    ; RFLAGS is R11 AND 0x3c7fd7, with bit 1 set.
    mov edx, r11d
    and edx, 0x3c7fd7
    or edx, 2
    xor rdx, [rsp + 32]
    or rax, rdx
    ; TF counts as a difference: a single-stepped thread leaves with IRETQ.
    mov edx, r11d
    and edx, 0x100
    or rax, rdx
    ; CS and SS are 0x33 and 0x2b, from IA32_STAR (gdt.rs).
    mov rdx, [rsp + 24]
    xor rdx, 0x33
    or rax, rdx
    mov rdx, [rsp + 48]
    xor rdx, 0x2b
    or rax, rdx
    pop rdx
    pop rax                        ; POP leaves ZF as the last OR set it
    jnz .return_with_iretq
    ; SYSRET leaves RSP alone, so it is loaded here. Interrupts are masked, and an
    ; NMI or a double fault on the user's stack has one of its own (IST).
    mov rsp, [rsp + 24]
    o64 sysret

.return_with_iretq:
    iretq
    
    ; Should never reach here - add marker for triple fault debugging
    mov dx, 0x2F8  ; COM2 port (debug/log output)
    mov al, 0xDD   ; Dead marker
    out dx, al
    hlt

.syscall_return_to_kernel:
    ; The reschedule above switched to a thread that resumes in Ring 0. GS is
    ; already the kernel's and the switch set up that thread's page table.
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    iretq

; This function switches from kernel to userspace
; Used when starting a new userspace thread
; Arguments:
;   rdi - user RIP (entry point)
;   rsi - user RSP (stack pointer)
;   rdx - user RFLAGS
syscall_return_to_userspace:
    ; Disable interrupts during the switch
    cli

    ; Switch to user GS for userspace
    swapgs

    ; Build IRETQ frame on stack
    ; We need: SS, RSP, RFLAGS, CS, RIP

    ; User data segment selector (SS)
    mov rax, 0x2b  ; User data selector with RPL=3
    push rax

    ; User stack pointer
    push rsi

    ; RFLAGS (with interrupts enabled)
    push rdx

    ; User code segment selector (CS)
    mov rax, 0x33  ; User code selector with RPL=3
    push rax

    ; User instruction pointer
    push rdi

    ; Trace that we're about to jump to Ring 3 with full frame info
    ; Save registers that might be clobbered
    push rdi
    push rsi
    push rdx
    push rcx
    push r8
    push r9
    push r10
    push r11
    
    ; Pass pointer to IRETQ frame
    mov rdi, rsp
    add rdi, 64                ; Skip 8 pushed registers to point to RIP
    call trace_iretq_to_ring3
    
    ; Restore registers
    pop r11
    pop r10
    pop r9
    pop r8
    pop rcx
    pop rdx
    pop rsi
    pop rdi

    ; Clear all registers to prevent information leaks
    xor rax, rax
    xor rbx, rbx
    xor rcx, rcx
    xor rdx, rdx
    xor rsi, rsi
    xor rdi, rdi
    xor rbp, rbp
    xor r8, r8
    xor r9, r9
    xor r10, r10
    xor r11, r11
    xor r12, r12
    xor r13, r13
    xor r14, r14
    xor r15, r15

    ; CRITICAL: Check if we need to switch CR3 before IRETQ (first userspace entry)
    ; The context switcher stores target CR3 in GS:64 (NEXT_CR3_OFFSET)
    ; If non-zero, switch to it and clear the flag
    push rax
    push rdx

    ; CRITICAL: Swap back to kernel GS to read next_cr3
    ; We're currently in user GS mode, but next_cr3 is in kernel GS
    swapgs

    ; Read next_cr3 from per-CPU data (GS:64)
    mov rax, qword [gs:64]

    ; Check if CR3 switch is needed (non-zero)
    test rax, rax
    jz .no_cr3_switch_first_entry_back_to_user

    ; Interrupts already disabled (CLI at function start line 260)
    ; Safe to switch CR3 now

    ; CRITICAL FIX: Clear next_cr3 BEFORE switching CR3!
    ; We must do this while kernel page tables are still active,
    ; because after CR3 switch the process page tables may not
    ; have the kernel per-CPU region mapped. Accessing [gs:64]
    ; after CR3 switch would cause a page fault -> triple fault.
    push rdx
    xor rdx, rdx
    mov qword [gs:64], rdx
    pop rdx

    ; NOW safe to switch CR3 to process page table
    ; Kernel per-CPU data already cleared while kernel PT was active
    mov cr3, rax

    ; Swap back to user GS for IRETQ
    swapgs

    jmp .after_cr3_check_first_entry

.no_cr3_switch_first_entry_back_to_user:
    ; No context switch, but we still need to restore the ORIGINAL process CR3!
    ; We saved it on entry at gs:[80] (SAVED_PROCESS_CR3_OFFSET)
    mov rax, qword [gs:80]             ; Read saved process CR3
    test rax, rax                      ; Check if it was saved (non-zero)
    jz .no_saved_cr3_first_entry       ; If 0, skip (shouldn't happen from userspace)

    ; Switch back to original process CR3
    mov cr3, rax

.no_saved_cr3_first_entry:
    ; Swap back to user GS for IRETQ
    swapgs

.after_cr3_check_first_entry:
    pop rdx
    pop rax

    ; Jump to userspace
    ; IRETQ will re-enable interrupts from the saved RFLAGS
    iretq
    
    ; Should never reach here - add marker for triple fault debugging
    mov dx, 0x2F8  ; COM2 port (debug/log output)
    mov al, 0xCC   ; Crash marker
    out dx, al
    hlt
