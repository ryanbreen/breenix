	.file	"kinds.c"
	.text
	.globl	main_task
	.type	main_task, %function
main_task:
	.file	1 "kinds.c"
	.loc	1 3 1
	bl	helper
	.loc	1 4 1
	bl	outside
	adrp	x0, table
	ldr	x0, [x0, :lo12:table]
	.loc	1 5 1
	ret
	.size	main_task, .-main_task
	.type	helper, %function
helper:
	.loc	1 9 1
	ret
	.size	helper, .-helper
.Ltmp0:
	.globl	_Z5scaleid
	.type	_Z5scaleid, %function
_Z5scaleid:
	.loc	1 12 1
	nop
	ret
	.size	_Z5scaleid, .-_Z5scaleid
	.weak	maybe
	.type	maybe, %function
maybe:
	ret
	.size	maybe, .-maybe
	.type	chosen, %gnu_indirect_function
	.globl	chosen
chosen:
	ret
	.size	chosen, .-chosen
	.type	chosen_local, %gnu_indirect_function
chosen_local:
	ret
	.size	chosen_local, .-chosen_local
	.weak	weak_missing
	.data
	.balign	8
	.globl	table
	.type	table, %object
table:
	.xword	main_task
	.xword	outside
	.xword	weak_missing
	.size	table, .-table
	.hidden	private_word
	.globl	private_word
	.type	private_word, %object
private_word:
	.word	7
	.size	private_word, 4
	.weak	weak_word
	.type	weak_word, %object
weak_word:
	.word	8
	.size	weak_word, 4
	.type	only_one, %gnu_unique_object
only_one:
	.word	9
	.size	only_one, 4
	.globl	café
	.type	café, %object
café:
	.word	10
	.size	café, 4
	.bss
	.local	counter
	.type	counter, %object
	.size	counter, 4
counter:
	.zero	4
	.comm	shared,16,8
	.section	.tdata,"awT",%progbits
	.globl	per_thread
	.type	per_thread, %object
per_thread:
	.word	1
	.size	per_thread, 4
	.section	.rodata.str1.1,"aMS",%progbits,1
greeting:
	.string	"hello"
	.string	"lo"
	.globl	limit
	.set	limit, 0x1234
	.section	.init_array,"aw",%init_array
	.xword	main_task
	.section	.text.pair,"axG",%progbits,pair,comdat
	.weak	pair
	.type	pair, %function
pair:
	ret
	.size	pair, .-pair
	.section	.note.sample,"a",%note
	.word	4, 4, 1
	.asciz	"ABC"
	.word	0x01020304
	.section	.note.GNU-stack,"",%progbits
	.ident	"sample"
