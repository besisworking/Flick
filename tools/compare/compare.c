// Те же четыре задачи, что в compare.flick (сравнение скорости, run.sh).
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static uint32_t Escape(float real, float imaginary) {
    float x = 0.0f, y = 0.0f;
    uint32_t count = 0;
    while (count < 64 && x * x + y * y <= 4.0f) {
        float next = x * x - y * y + real;
        y = 2.0f * x * y + imaginary;
        x = next;
        count++;
    }
    return count;
}

static uint64_t Mandelbrot(void) {
    uint64_t total = 0;
    for (int row = 0; row < 384; row++) {
        float imaginary = (float)row / 192.0f - 1.0f;
        for (int column = 0; column < 384; column++) {
            float real = (float)column / 128.0f - 2.0f;
            total += Escape(real, imaginary);
        }
    }
    return total;
}

typedef struct { float x, y, z; } Vector3;
typedef struct { Vector3 position, velocity; uint32_t bounces; } Projectile;
enum { ProjectileCount = 65536 };

static float Projectiles(void) {
    Projectile *projectiles = malloc(sizeof(Projectile) * ProjectileCount);
    for (int i = 0; i < ProjectileCount; i++) {
        projectiles[i] = (Projectile){{0.0f, 1.0f, 0.0f}, {3.0f, 9.0f, 1.5f}, 0};
    }
    Vector3 gravity = {0.0f, -9.81f, 0.0f};
    for (int step = 0; step < 32; step++) {
        for (int i = 0; i < ProjectileCount; i++) {
            Projectile *p = &projectiles[i];
            Vector3 velocity = {p->velocity.x + gravity.x * 0.016f, p->velocity.y + gravity.y * 0.016f,
                                p->velocity.z + gravity.z * 0.016f};
            velocity.x *= 0.999f;
            velocity.y *= 0.999f;
            velocity.z *= 0.999f;
            Vector3 position = {p->position.x + velocity.x * 0.016f, p->position.y + velocity.y * 0.016f,
                                p->position.z + velocity.z * 0.016f};
            if (position.y < 0.0f) {
                position.y = 0.0f - position.y;
                velocity.y = 0.0f - velocity.y * 0.8f;
                p->bounces++;
            }
            p->position = position;
            p->velocity = velocity;
        }
    }
    float answer = projectiles[ProjectileCount - 1].position.x;
    free(projectiles);
    return answer;
}

typedef struct { uint64_t state; } Random;
static uint64_t NextUInt64(Random *random) {
    uint64_t value = random->state;
    value ^= value >> 12;
    value ^= value << 25;
    value ^= value >> 27;
    random->state = value;
    return value * 0x2545F4914F6CDD1DULL;
}

static void SiftDown(uint32_t *values, size_t start, size_t end) {
    uint32_t placed = values[start];
    size_t hole = start;
    size_t lastWithTwo = (end - 1) / 2;
    while (hole < lastWithTwo) {
        size_t child = hole * 2 + 1;
        if (values[child] < values[child + 1]) child++;
        values[hole] = values[child];
        hole = child;
    }
    if (end % 2 == 0 && hole == (end - 2) / 2) {
        values[hole] = values[end - 1];
        hole = end - 1;
    }
    while (hole > start) {
        size_t parent = (hole - 1) / 2;
        if (!(values[parent] < placed)) break;
        values[hole] = values[parent];
        hole = parent;
    }
    values[hole] = placed;
}

static void Sort(uint32_t *values, size_t count) {
    if (count < 2) return;
    for (size_t start = count / 2; start > 0;) SiftDown(values, --start, count);
    for (size_t end = count; end > 1;) {
        end--;
        uint32_t largest = values[0];
        values[0] = values[end];
        values[end] = largest;
        SiftDown(values, 0, end);
    }
}

enum { SortCount = 100000 };
static uint32_t Sorting(void) {
    uint32_t *numbers = malloc(sizeof(uint32_t) * SortCount);
    Random random = {12345};
    for (int i = 0; i < SortCount; i++) numbers[i] = (uint32_t)(NextUInt64(&random) >> 32);
    Sort(numbers, SortCount);
    uint32_t answer = numbers[SortCount / 2];
    free(numbers);
    return answer;
}

static uint32_t CrcTable[256];
static void FillCrcTable(void) {
    for (uint32_t n = 0; n < 256; n++) {
        uint32_t c = n;
        for (int k = 0; k < 8; k++) c = c & 1 ? 0xEDB88320u ^ (c >> 1) : c >> 1;
        CrcTable[n] = c;
    }
}

enum { DataCount = 262144 };
static uint32_t Checksums(void) {
    uint8_t *data = calloc(DataCount, 1);
    Random random = {7};
    for (int i = 0; i < DataCount; i++) {
        uint64_t word = NextUInt64(&random) % 16;
        data[i] = word < 3 ? 32 : (uint8_t)(97 + word);
    }
    uint32_t low = 1, high = 0;
    for (size_t start = 0; start < DataCount;) {
        size_t end = start + 5552 < DataCount ? start + 5552 : DataCount;
        for (size_t i = start; i < end; i++) {
            low += data[i];
            high += low;
        }
        low %= 65521;
        high %= 65521;
        start = end;
    }
    uint32_t crc = 0xFFFFFFFFu;
    for (size_t i = 0; i < DataCount; i++) crc = CrcTable[(crc ^ data[i]) & 0xFF] ^ crc >> 8;
    free(data);
    return ((high << 16) | low) + (crc ^ 0xFFFFFFFFu);
}

static double Now(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return time.tv_sec * 1e3 + time.tv_nsec / 1e6;
}

static int Compare(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static volatile uint64_t sink;

int main(void) {
    FillCrcTable();
    uint32_t bits;
    double times[1000];
    const char *names[4] = {"Mandelbrot", "Projectiles", "Sorting", "Checksums"};
    for (int which = 0; which < 4; which++) {
        int runs = 0;
        double began = Now();
        uint64_t answer = 0;
        while (runs < 1000 && (runs < 10 || Now() - began < 1000.0)) {
            double t = Now();
            switch (which) {
            case 0: answer = Mandelbrot(); break;
            case 1: { float f = Projectiles(); memcpy(&bits, &f, 4); answer = bits; break; }
            case 2: answer = Sorting(); break;
            default: answer = Checksums(); break;
            }
            times[runs++] = Now() - t;
            sink = answer;
        }
        qsort(times, runs, sizeof(double), Compare);
        printf("%s %.3f %.3f %llu\n", names[which], times[0], times[runs / 2], (unsigned long long)answer);
    }
    return 0;
}
