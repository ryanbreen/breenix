#include <stdio.h>

static int plots = 12;

int count(int open)
{
    int n = 0;
    for (int i = 0; i < plots; i++)
        n += open;
    return n;
}

int main(void)
{
    printf("plots: %d\n", count(1));
    return 0;
}
