#define text(v) # v
#define text_of(v) text(v)
#define field(name, kind) show(#name ": " kind, rec_ ## name, \
                               name ## _len)
#define HEADER(bits) table ## bits
#define join(l, r) l ## r
#define join_values(l, r) join(l, r)
#define TOPSIDE "whole"
#define SIDE SIDE ", half"
field(age, "%d");
puts(text(find("a\tb", '\\', "\"")  // a comment is white space
     != 0) text( ; @\r ));
#include text_of(HEADER(64).h)
join(TOP, SIDE);
join_values(TOP, SIDE)
