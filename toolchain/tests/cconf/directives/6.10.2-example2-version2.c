#define WIDTH 32
#if WIDTH > 32
# define TABLE "table64.h"
#elif WIDTH
# define TABLE "table32.h"
#else
# define TABLE "tableany.h"
#endif
#include TABLE
