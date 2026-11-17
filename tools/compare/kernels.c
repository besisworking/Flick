// Те же задачи, что в kernels.flick: маленькие ядра, каждое — про одну сторону генератора
// кода (массивы, вызовы, ветвления, дробные числа, структуры, память). Сравнение Flick с C:
//   clang -O3 -march=x86-64-v3 -ffp-contract=off -o kernels kernels.c -lm && ./kernels
// Печатает «задача лучшее медиана ответ» (мс), как compare.c. Таблицу сравнения с Flick
// печатает `tools/dev/kernels.sh`.
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct { uint64_t state; } Random;
static uint64_t NextUInt64(Random *random) {
    uint64_t value = random->state;
    value ^= value >> 12;
    value ^= value << 25;
    value ^= value >> 27;
    random->state = value;
    return value * 0x2545F4914F6CDD1DULL;
}

// 1. Решето Эратосфена: простые числа меньше 2 000 000.
enum { SieveLimit = 2000000 };
static uint64_t Sieve(void) {
    uint8_t *composite = calloc(SieveLimit, 1);
    uint64_t count = 0;
    for (size_t number = 2; number < SieveLimit; number++) {
        if (composite[number]) continue;
        count++;
        for (size_t multiple = number * number; multiple < SieveLimit; multiple += number) composite[multiple] = 1;
    }
    free(composite);
    return count;
}

// 2. Произведение матриц 96 × 96 (float64).
enum { MatrixSide = 96 };
static uint64_t MatrixProduct(void) {
    size_t cells = MatrixSide * MatrixSide;
    double *a = malloc(sizeof(double) * cells), *b = malloc(sizeof(double) * cells), *c = malloc(sizeof(double) * cells);
    for (size_t i = 0; i < cells; i++) {
        a[i] = (double)(i % 17) * 0.5;
        b[i] = (double)(i % 13) - 6.0;
    }
    for (size_t row = 0; row < MatrixSide; row++) {
        for (size_t column = 0; column < MatrixSide; column++) {
            double sum = 0.0;
            for (size_t k = 0; k < MatrixSide; k++) sum += a[row * MatrixSide + k] * b[k * MatrixSide + column];
            c[row * MatrixSide + column] = sum;
        }
    }
    double total = 0.0;
    for (size_t i = 0; i < cells; i++) total += c[i];
    free(a); free(b); free(c);
    uint64_t bits;
    memcpy(&bits, &total, 8);
    return bits;
}

// 3. Задача тел: 8 тел, 2000 шагов.
typedef struct { double x, y, z, vx, vy, vz, mass; } Body;
enum { BodyCount = 8 };
static uint64_t Bodies(void) {
    Body bodies[BodyCount];
    for (int i = 0; i < BodyCount; i++) {
        double n = (double)i;
        bodies[i] = (Body){n * 1.5, n * n * 0.25, 3.0 - n, 0.1 * n, 0.5 - 0.05 * n, 0.02 * n, 1.0 + 0.5 * n};
    }
    for (int step = 0; step < 2000; step++) {
        for (int i = 0; i < BodyCount; i++) {
            for (int j = i + 1; j < BodyCount; j++) {
                double dx = bodies[i].x - bodies[j].x, dy = bodies[i].y - bodies[j].y, dz = bodies[i].z - bodies[j].z;
                double squared = dx * dx + dy * dy + dz * dz + 0.01;
                double magnitude = 0.001 / (squared * sqrt(squared));
                bodies[i].vx -= dx * bodies[j].mass * magnitude;
                bodies[i].vy -= dy * bodies[j].mass * magnitude;
                bodies[i].vz -= dz * bodies[j].mass * magnitude;
                bodies[j].vx += dx * bodies[i].mass * magnitude;
                bodies[j].vy += dy * bodies[i].mass * magnitude;
                bodies[j].vz += dz * bodies[i].mass * magnitude;
            }
        }
        for (int i = 0; i < BodyCount; i++) {
            bodies[i].x += 0.01 * bodies[i].vx;
            bodies[i].y += 0.01 * bodies[i].vy;
            bodies[i].z += 0.01 * bodies[i].vz;
        }
    }
    double energy = 0.0;
    for (int i = 0; i < BodyCount; i++) {
        energy += 0.5 * bodies[i].mass * (bodies[i].vx * bodies[i].vx + bodies[i].vy * bodies[i].vy + bodies[i].vz * bodies[i].vz);
    }
    uint64_t bits;
    memcpy(&bits, &energy, 8);
    return bits;
}

// 4. Числа Фибоначчи рекурсией: вызовы функций.
static uint64_t Fibonacci(uint64_t number) {
    return number < 2 ? number : Fibonacci(number - 1) + Fibonacci(number - 2);
}

// 5. Хеш-таблица с открытой адресацией: 40 000 вставок и 80 000 поисков.
enum { TableSlots = 65536 };
static uint64_t HashTable(void) {
    uint64_t *keys = calloc(TableSlots, 8), *values = calloc(TableSlots, 8);
    Random random = {99};
    for (uint64_t i = 0; i < 40000; i++) {
        uint64_t key = (NextUInt64(&random) >> 20) | 1;
        size_t slot = (key * 0x9E3779B97F4A7C15ULL) >> 48;
        while (keys[slot] != 0 && keys[slot] != key) slot = (slot + 1) & (TableSlots - 1);
        keys[slot] = key;
        values[slot] += i;
    }
    Random again = {99};
    uint64_t total = 0;
    for (uint64_t i = 0; i < 80000; i++) {
        uint64_t key = (NextUInt64(&again) >> 20) | 1;
        if (i % 2 == 1) key += 2;
        size_t slot = (key * 0x9E3779B97F4A7C15ULL) >> 48;
        while (keys[slot] != 0 && keys[slot] != key) slot = (slot + 1) & (TableSlots - 1);
        if (keys[slot] == key) total += values[slot];
    }
    free(keys); free(values);
    return total;
}

// 6. Разбор текста: слова и числа в 512 КБ байтов.
enum { TextCount = 524288 };
static uint64_t TextScan(void) {
    uint8_t *text = malloc(TextCount);
    Random random = {5};
    for (size_t i = 0; i < TextCount; i++) {
        uint64_t pick = NextUInt64(&random) % 32;
        text[i] = pick < 5 ? 32 : pick < 12 ? (uint8_t)(48 + pick - 5) : (uint8_t)(97 + pick - 12);
    }
    uint64_t words = 0, numbers = 0, value = 0;
    int inside = 0;
    for (size_t i = 0; i < TextCount; i++) {
        uint8_t byte = text[i];
        if (byte == 32) {
            inside = 0;
            numbers += value;
            value = 0;
        } else {
            if (!inside) words++;
            inside = 1;
            if (byte >= 48 && byte <= 57) value = (value * 10 + (byte - 48)) & 0xFFFFFF;
        }
    }
    free(text);
    return words * 1000003 + numbers + value;
}

// 7. Двоичный поиск: 200 000 запросов в 65 536 числах.
enum { SearchCount = 65536 };
static uint64_t BinarySearch(void) {
    uint32_t *numbers = malloc(sizeof(uint32_t) * SearchCount);
    for (uint32_t i = 0; i < SearchCount; i++) numbers[i] = i * 3 + 1;
    Random random = {321};
    uint64_t total = 0;
    for (int query = 0; query < 200000; query++) {
        uint32_t wanted = (uint32_t)(NextUInt64(&random) % (SearchCount * 3));
        size_t low = 0, high = SearchCount;
        while (low < high) {
            size_t middle = (low + high) / 2;
            if (numbers[middle] < wanted) low = middle + 1; else high = middle;
        }
        total += low;
    }
    free(numbers);
    return total;
}

// 8. Быстрая сортировка 100 000 чисел (рекурсия, обмены).
static void QuickSortRange(uint32_t *values, size_t low, size_t high) {
    while (high - low > 1) {
        uint32_t pivot = values[low + (high - low - 1) / 2];
        size_t left = low, right = high - 1;
        for (;;) {
            while (values[left] < pivot) left++;
            while (values[right] > pivot) right--;
            if (left >= right) break;
            uint32_t swapped = values[left];
            values[left] = values[right];
            values[right] = swapped;
            left++;
            right--;
        }
        QuickSortRange(values, low, right + 1);
        low = right + 1;
    }
}
enum { QuickCount = 100000 };
static uint64_t QuickSort(void) {
    uint32_t *numbers = malloc(sizeof(uint32_t) * QuickCount);
    Random random = {777};
    for (int i = 0; i < QuickCount; i++) numbers[i] = (uint32_t)(NextUInt64(&random) >> 32);
    QuickSortRange(numbers, 0, QuickCount);
    uint64_t answer = (uint64_t)numbers[QuickCount / 2] + numbers[0] + numbers[QuickCount - 1];
    free(numbers);
    return answer;
}

// 9. Самая длинная цепочка Коллатца для начал меньше 100 000.
static uint64_t Collatz(void) {
    uint64_t best = 0, bestStart = 0;
    for (uint64_t start = 1; start < 100000; start++) {
        uint64_t number = start, steps = 0;
        while (number != 1) {
            number = number % 2 == 0 ? number / 2 : number * 3 + 1;
            steps++;
        }
        if (steps > best) {
            best = steps;
            bestStart = start;
        }
    }
    return bestStart * 1000 + best;
}

// 10. Перемешивание битов: splitmix64, подсчёт единиц, вращения — 2 млн шагов.
static uint64_t BitMix(void) {
    uint64_t state = 0x1234567, total = 0;
    for (int i = 0; i < 2000000; i++) {
        state += 0x9E3779B97F4A7C15ULL;
        uint64_t z = state;
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ULL;
        z = (z ^ (z >> 27)) * 0x94D049BB133111EBULL;
        z ^= z >> 31;
        total += (uint64_t)__builtin_popcountll(z) + ((z << 13) | (z >> 51));
    }
    return total;
}

// 11. Скалярное произведение и y += a·x над float32: 4096 чисел, 256 раз.
enum { VectorCount = 4096 };
static uint64_t FloatArrays(void) {
    float *x = malloc(sizeof(float) * VectorCount), *y = malloc(sizeof(float) * VectorCount);
    for (int i = 0; i < VectorCount; i++) {
        x[i] = (float)(i % 31) * 0.125f;
        y[i] = (float)(i % 7) - 3.0f;
    }
    float total = 0.0f;
    for (int round = 0; round < 256; round++) {
        float dot = 0.0f;
        for (int i = 0; i < VectorCount; i++) dot += x[i] * y[i];
        float scale = dot > 0.0f ? 0.0001f : -0.0001f;
        for (int i = 0; i < VectorCount; i++) y[i] += scale * x[i];
        total += dot * 0.001f;
    }
    free(x); free(y);
    uint32_t bits;
    memcpy(&bits, &total, 4);
    return bits;
}

// 12. «Жизнь» на поле 128 × 128, 60 поколений.
enum { LifeSide = 128 };
static uint64_t Life(void) {
    size_t cells = LifeSide * LifeSide;
    uint8_t *now = calloc(cells, 1), *next = calloc(cells, 1);
    Random random = {2024};
    for (size_t i = 0; i < cells; i++) now[i] = NextUInt64(&random) % 3 == 0;
    for (int generation = 0; generation < 60; generation++) {
        for (size_t row = 1; row + 1 < LifeSide; row++) {
            for (size_t column = 1; column + 1 < LifeSide; column++) {
                size_t at = row * LifeSide + column;
                int around = now[at - LifeSide - 1] + now[at - LifeSide] + now[at - LifeSide + 1]
                    + now[at - 1] + now[at + 1]
                    + now[at + LifeSide - 1] + now[at + LifeSide] + now[at + LifeSide + 1];
                next[at] = around == 3 || (around == 2 && now[at]);
            }
        }
        uint8_t *swapped = now;
        now = next;
        next = swapped;
    }
    uint64_t alive = 0;
    for (size_t i = 0; i < cells; i++) alive += now[i];
    free(now); free(next);
    return alive;
}

// 13. Виртуальная машина: разбор команд по номеру — 2 млн команд.
enum { OperationLoad, OperationAdd, OperationMultiply, OperationXorShift, OperationDecrement, OperationJumpIfNotZero, OperationHalt };
typedef struct { uint8_t code, target, source; uint64_t value; } Command;
static uint64_t VirtualMachine(void) {
    Command *program = malloc(sizeof(Command) * 9);
    program[0] = (Command){OperationLoad, 0, 0, 400000};
    program[1] = (Command){OperationLoad, 1, 0, 1};
    program[2] = (Command){OperationLoad, 2, 0, 7};
    program[3] = (Command){OperationMultiply, 1, 2, 0};
    program[4] = (Command){OperationAdd, 1, 0, 0};
    program[5] = (Command){OperationXorShift, 1, 0, 13};
    program[6] = (Command){OperationDecrement, 0, 0, 0};
    program[7] = (Command){OperationJumpIfNotZero, 0, 0, 3};
    program[8] = (Command){OperationHalt, 0, 0, 0};
    uint64_t *registers = calloc(4, 8);
    size_t at = 0;
    uint64_t executed = 0;
    for (;;) {
        Command command = program[at];
        executed++;
        size_t target = command.target;
        if (command.code == OperationLoad) {
            registers[target] = command.value;
            at++;
        } else if (command.code == OperationAdd) {
            registers[target] += registers[command.source];
            at++;
        } else if (command.code == OperationMultiply) {
            registers[target] *= registers[command.source];
            at++;
        } else if (command.code == OperationXorShift) {
            registers[target] ^= registers[target] >> command.value;
            at++;
        } else if (command.code == OperationDecrement) {
            registers[target]--;
            at++;
        } else if (command.code == OperationJumpIfNotZero) {
            at = registers[target] != 0 ? (size_t)command.value : at + 1;
        } else {
            break;
        }
    }
    uint64_t answer = registers[1] + executed;
    free(program); free(registers);
    return answer;
}

// 14. Дерево: 65 535 узлов, выделенных по одному; сумма по обходу.
typedef struct Node { struct Node *left, *right; uint64_t value; } Node;
static Node *BuildTree(Node *pool, size_t *used, int depth, uint64_t value) {
    Node *node = &pool[(*used)++];
    node->value = value;
    if (depth == 0) {
        node->left = node->right = NULL;
    } else {
        node->left = BuildTree(pool, used, depth - 1, value * 2);
        node->right = BuildTree(pool, used, depth - 1, value * 2 + 1);
    }
    return node;
}
static uint64_t SumTree(const Node *node) {
    return node == NULL ? 0 : node->value + SumTree(node->left) + SumTree(node->right);
}
static uint64_t Tree(void) {
    Node *pool = malloc(sizeof(Node) * 65536);
    size_t used = 0;
    Node *root = BuildTree(pool, &used, 15, 1);
    uint64_t total = SumTree(root) + used;
    free(pool);
    return total;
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
static volatile uint64_t fibonacciInput = 30;

// Без аргументов — все ядра; с именем ядра — только оно (так `tools/dev/kernels.sh` мерит
// C и Flick по очереди, ядро за ядром).
int main(int argc, char **argv) {
    static double times[1000];
    const char *names[] = {"Sieve", "MatrixProduct", "Bodies", "Fibonacci", "HashTable", "TextScan", "BinarySearch",
                           "QuickSort", "Collatz", "BitMix", "FloatArrays", "Life", "VirtualMachine", "Tree"};
    for (int which = 0; which < 14; which++) {
        if (argc > 1 && strcmp(argv[1], names[which]) != 0) continue;
        int runs = 0;
        double began = Now();
        uint64_t answer = 0;
        while (runs < 1000 && (runs < 10 || Now() - began < 700.0)) {
            double t = Now();
            switch (which) {
            case 0: answer = Sieve(); break;
            case 1: answer = MatrixProduct(); break;
            case 2: answer = Bodies(); break;
            case 3: answer = Fibonacci(fibonacciInput); break;
            case 4: answer = HashTable(); break;
            case 5: answer = TextScan(); break;
            case 6: answer = BinarySearch(); break;
            case 7: answer = QuickSort(); break;
            case 8: answer = Collatz(); break;
            case 9: answer = BitMix(); break;
            case 10: answer = FloatArrays(); break;
            case 11: answer = Life(); break;
            case 12: answer = VirtualMachine(); break;
            default: answer = Tree(); break;
            }
            times[runs++] = Now() - t;
            sink = answer;
        }
        qsort(times, runs, sizeof(double), Compare);
        printf("%s %.3f %.3f %llu\n", names[which], times[0], times[runs / 2], (unsigned long long)answer);
    }
    return 0;
}
