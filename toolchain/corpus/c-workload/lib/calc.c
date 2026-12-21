/* A recursive-descent evaluator for integer expressions:
 *   expr    := term (('+' | '-') term)*
 *   term    := unary (('*' | '/' | '%') unary)*
 *   unary   := '-' unary | primary
 *   primary := digits | '(' expr ')'
 * Sums and products wrap as unsigned 64-bit values do; division by zero is an error. */
#include "work.h"

struct parser {
    const char *at;
    const char *error;
};

/* Record the first error; every level returns 0 once one is set. */
static unsigned long long error(struct parser *p, const char *what) {
    if (!p->error)
        p->error = what;
    return 0;
}

static void space(struct parser *p) {
    while (*p->at == ' ' || *p->at == '\t')
        p->at++;
}

static unsigned long long expr(struct parser *p);

static unsigned long long primary(struct parser *p) {
    space(p);
    if (*p->at == '(') {
        p->at++;
        unsigned long long v = expr(p);
        space(p);
        if (p->error)
            return 0;
        if (*p->at != ')')
            return error(p, "missing )");
        p->at++;
        return v;
    }
    if (*p->at < '0' || *p->at > '9')
        return error(p, "expected a number");
    unsigned long long v = 0;
    while (*p->at >= '0' && *p->at <= '9')
        v = v * 10 + (unsigned)(*p->at++ - '0');
    return v;
}

static unsigned long long unary(struct parser *p) {
    space(p);
    if (*p->at == '-') {
        p->at++;
        return 0 - unary(p);
    }
    return primary(p);
}

static unsigned long long term(struct parser *p) {
    unsigned long long v = unary(p);
    while (!p->error) {
        space(p);
        char op = *p->at;
        if (op != '*' && op != '/' && op != '%')
            break;
        p->at++;
        unsigned long long r = unary(p);
        if (p->error)
            break;
        if (op == '*') {
            v *= r;
            continue;
        }
        if (r == 0)
            return error(p, "division by zero");
        long long a = (long long)v, b = (long long)r;
        if (b == -1)
            v = op == '/' ? 0 - v : 0;
        else
            v = (unsigned long long)(op == '/' ? a / b : a % b);
    }
    return v;
}

static unsigned long long expr(struct parser *p) {
    unsigned long long v = term(p);
    while (!p->error) {
        space(p);
        if (*p->at == '+') {
            p->at++;
            v += term(p);
        } else if (*p->at == '-') {
            p->at++;
            v -= term(p);
        } else {
            break;
        }
    }
    return v;
}

int calc_eval(const char *text, long long *value, const char **message) {
    struct parser p = { text, 0 };
    unsigned long long v = expr(&p);
    space(&p);
    if (!p.error && *p.at != 0)
        error(&p, "unexpected character");
    if (p.error) {
        *message = p.error;
        return -1;
    }
    *value = (long long)v;
    return 0;
}
