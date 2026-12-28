extern long choice;

long dso_choice = 29;
long inner_data = 31;
long *dso_slot = &dso_choice;
long *choice_slot = &choice;

static void inner_init(void) { inner_data += 1; }

__attribute__((used, section(".init_array")))
static void (*const init[])(void) = {inner_init};

static void inner_ends_second(void) { inner_data -= 1; }
static void inner_ends_first(void) { inner_data -= 2; }

__attribute__((used, section(".fini_array")))
static void (*const fini[])(void) = {inner_ends_second, inner_ends_first};

/* The link names this as DT_FINI. */
void inner_fini(void) { inner_data = 0; }

void inner_function(void) { inner_data += 2; }
