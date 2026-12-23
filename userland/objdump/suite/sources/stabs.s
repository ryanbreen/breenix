	.text
	.stabs	"stab.c",100,0,0,main
	.stabs	"int:t1=r1;-2147483648;2147483647;",128,0,0,0
	.stabs	"main:F1",36,0,3,main
main:
	.stabn	68,0,4,0
	nop
	.stabs	"count:G1",32,0,0,0
	.stabd	68,0,5
	ret
	.stabs	"",100,0,0,.
