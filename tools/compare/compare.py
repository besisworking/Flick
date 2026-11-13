# Те же четыре задачи, что в compare.flick (сравнение скорости, run.sh).
# В Python нет 32-битных дробных: Мандельброт и снаряды считаются в 64-битных (ответы
# могут чуть отличаться); целые — с маской 64 бит.
import time

MASK = (1 << 64) - 1


def escape(real, imaginary):
    x = y = 0.0
    count = 0
    while count < 64 and x * x + y * y <= 4.0:
        x, y = x * x - y * y + real, 2.0 * x * y + imaginary
        count += 1
    return count


def mandelbrot():
    total = 0
    for row in range(384):
        imaginary = row / 192.0 - 1.0
        for column in range(384):
            total += escape(column / 128.0 - 2.0, imaginary)
    return total


def projectiles():
    count = 65536
    position = [[0.0, 1.0, 0.0] for _ in range(count)]
    velocity = [[3.0, 9.0, 1.5] for _ in range(count)]
    bounces = [0] * count
    step_y = -9.81 * 0.016
    for _ in range(32):
        for i in range(count):
            v = velocity[i]
            p = position[i]
            vx = v[0] * 0.999
            vy = (v[1] + step_y) * 0.999
            vz = v[2] * 0.999
            px = p[0] + vx * 0.016
            py = p[1] + vy * 0.016
            pz = p[2] + vz * 0.016
            if py < 0.0:
                py = -py
                vy = -(vy * 0.8)
                bounces[i] += 1
            p[0], p[1], p[2] = px, py, pz
            v[0], v[1], v[2] = vx, vy, vz
    return position[-1][0]


class Random:
    def __init__(self, seed):
        self.state = seed

    def next(self):
        value = self.state
        value ^= value >> 12
        value ^= (value << 25) & MASK
        value ^= value >> 27
        self.state = value
        return (value * 0x2545F4914F6CDD1D) & MASK


def sift_down(values, start, end):
    placed = values[start]
    hole = start
    last_with_two = (end - 1) // 2
    while hole < last_with_two:
        child = hole * 2 + 1
        if values[child] < values[child + 1]:
            child += 1
        values[hole] = values[child]
        hole = child
    if end % 2 == 0 and hole == (end - 2) // 2:
        values[hole] = values[end - 1]
        hole = end - 1
    while hole > start:
        parent = (hole - 1) // 2
        if not values[parent] < placed:
            break
        values[hole] = values[parent]
        hole = parent
    values[hole] = placed


def heap_sort(values):
    count = len(values)
    for start in range(count // 2 - 1, -1, -1):
        sift_down(values, start, count)
    for end in range(count - 1, 0, -1):
        values[0], values[end] = values[end], values[0]
        sift_down(values, 0, end)


def sorting():
    random = Random(12345)
    numbers = [random.next() >> 32 for _ in range(100000)]
    heap_sort(numbers)
    return numbers[50000]


CRC_TABLE = []
for n in range(256):
    c = n
    for _ in range(8):
        c = 0xEDB88320 ^ (c >> 1) if c & 1 else c >> 1
    CRC_TABLE.append(c)


def checksums():
    random = Random(7)
    data = bytearray(262144)
    for i in range(len(data)):
        word = random.next() % 16
        data[i] = 32 if word < 3 else 97 + word
    low, high = 1, 0
    for start in range(0, len(data), 5552):
        for byte in data[start:start + 5552]:
            low += byte
            high += low
        low %= 65521
        high %= 65521
    crc = 0xFFFFFFFF
    for byte in data:
        crc = CRC_TABLE[(crc ^ byte) & 0xFF] ^ (crc >> 8)
    return (((high << 16) | low) + (crc ^ 0xFFFFFFFF)) & 0xFFFFFFFF


def measure(name, run):
    times = []
    began = time.perf_counter()
    answer = 0
    while len(times) < 3 or (len(times) < 10 and time.perf_counter() - began < 5):
        start = time.perf_counter()
        answer = run()
        times.append((time.perf_counter() - start) * 1e3)
    times.sort()
    print(f"{name} {times[0]:.3f} {times[len(times) // 2]:.3f} {answer}")


import struct

measure("Mandelbrot", mandelbrot)
measure("Projectiles", lambda: struct.unpack("<I", struct.pack("<f", projectiles()))[0])
measure("Sorting", sorting)
measure("Checksums", checksums)
