#define DOUBLE_HASH # ## #
#define quote(text) #text
#define quote_value(text) quote(text)
#define beside(left, right) quote_value(left DOUBLE_HASH right)
const char *row = beside(north, south);
