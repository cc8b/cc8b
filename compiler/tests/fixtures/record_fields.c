typedef unsigned char u8;
typedef struct { u8 a, b, c, d, e, f, g; } Record;
Record rows[32];
void bench(u8 i) {
    i &= 31;
    rows[i].a = rows[i].b + rows[i].c;
    rows[i].d = rows[i].e + rows[i].f;
}
