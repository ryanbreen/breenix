#define log(...) record(stdout, __VA_ARGS__)
#define quote_all(...) save(#__VA_ARGS__)
#define check(ok, ...) ((ok) ? keep(#ok) : \
                        drop(__VA_ARGS__))
log("start");
log("%s=%d\n", key, value);
quote_all(red, green and "blue",   3.);
check(n<=max, "%d is over %d", n, max);
