#include <stdio.h>
#include <stdlib.h>

static int plots = 14;

int count(int open)
{
    int n = 0;
    for (int i = 0; i < plots; i++)
        n += open;
    return n;
}

int main(int argc, char **argv)
{
    int open = argc > 1 ? atoi(argv[1]) : 1;
    printf("plots: %d\n", count(open));
    return 0;
}
