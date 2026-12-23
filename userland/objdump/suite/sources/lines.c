int visible = 3;
static int hidden[4];
extern int elsewhere;
extern int call_out(int);

static inline int square(int x)
{
    return x * x;
}

__attribute__((noinline))
static int
helper(int a)
{
    static int calls;
    calls++;
    return a + hidden[a & 3] + calls;
}

int entry(int a)
{
    int total = visible;
    for (int i = 0; i < a; i++)
        total += square(i) + helper(i);
    return total + call_out(elsewhere);
}
