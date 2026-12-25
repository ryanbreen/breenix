#define base 10
#define grow(v) grow(base + (v))
#undef base
#define base 20
alias(k);
#define alias grow
alias(k);
#define node node->next
grow(grow(node));
#define args 1,2
alias(base*(3,4)/args);
#define half alias(-
half 5) | half 6);
#define call(fn) fn(args)
call
  (grow) & call(call);
#define same(v) v
same(same(alias)(0) + same)(3);
#define word() long
#define glue(l, r) l ## r
word() list[same()] = { same(1), glue(in, out), glue(in, ), glue(, out), glue(, ) };
#define text(v) # v
char names[2][8] = { text(plain), text() };
