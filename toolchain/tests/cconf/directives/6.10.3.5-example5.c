#define run(a, b, c) a ## b ## c
enum { run(k, 1, 2), run(k, 3, ), run(k, , 4), run(, k, 5),
       run(k6, , ), run(, k7, ), run(, , k8), run(, , ) };
