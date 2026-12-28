/* ELF gABI "Initialization and Termination Functions". KD_NAME tells the two
 * objects built from this file apart. The program supplies the functions. */

extern void kd_started(char name);
extern void kd_note(const char *text);

static const char first_to_run[] = {KD_NAME, '2', 0};
static const char last_to_run[] = {KD_NAME, '1', 0};

__attribute__((constructor)) static void start(void) { kd_started(KD_NAME); }

/* The array is walked from its last slot to its first, and a lower priority
 * number is an earlier slot. */
__attribute__((destructor(101))) static void finish_last(void) { kd_note(last_to_run); }
__attribute__((destructor(102))) static void finish_first(void) { kd_note(first_to_run); }
