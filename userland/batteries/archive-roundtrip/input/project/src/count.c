#include <stdio.h>

/* Count the lines on standard input. */
int main(void)
{
	int c, lines = 0;

	while ((c = getchar()) != EOF)
		if (c == '\n')
			lines++;
	printf("%d\n", lines);
	return 0;
}
