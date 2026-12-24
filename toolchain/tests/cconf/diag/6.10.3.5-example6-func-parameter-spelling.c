#define LIMIT (8 * 4)
#define LIMIT    (8 /* one */ * /* two */ 4)   /* three */
#define SCALE(v) ( v * 2 )
#define SCALE( v )( \
        v /* a comment that
        goes on */ *	2 )
#define SCALE(w) ( w * 2 ) // v has another name
