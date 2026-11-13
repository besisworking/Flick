// Те же четыре задачи, что в compare.flick (сравнение скорости, run.sh).
import java.util.Arrays;
import java.util.function.LongSupplier;

public class Compare {
    static int escape(float real, float imaginary) {
        float x = 0, y = 0;
        int count = 0;
        while (count < 64 && x * x + y * y <= 4.0f) {
            float next = x * x - y * y + real;
            y = 2.0f * x * y + imaginary;
            x = next;
            count++;
        }
        return count;
    }

    static long mandelbrot() {
        long total = 0;
        for (int row = 0; row < 384; row++) {
            float imaginary = (float) row / 192.0f - 1.0f;
            for (int column = 0; column < 384; column++) {
                float real = (float) column / 128.0f - 2.0f;
                total += escape(real, imaginary);
            }
        }
        return total;
    }

    static final class Vector3 {
        float x, y, z;
        Vector3(float x, float y, float z) { this.x = x; this.y = y; this.z = z; }
    }

    static final class Projectile {
        Vector3 position, velocity;
        int bounces;
    }

    static final int ProjectileCount = 65536;

    static float projectiles() {
        Projectile[] items = new Projectile[ProjectileCount];
        for (int i = 0; i < ProjectileCount; i++) {
            Projectile p = new Projectile();
            p.position = new Vector3(0, 1, 0);
            p.velocity = new Vector3(3, 9, 1.5f);
            items[i] = p;
        }
        Vector3 gravity = new Vector3(0, -9.81f, 0);
        for (int step = 0; step < 32; step++) {
            for (Projectile p : items) {
                float vx = (p.velocity.x + gravity.x * 0.016f) * 0.999f;
                float vy = (p.velocity.y + gravity.y * 0.016f) * 0.999f;
                float vz = (p.velocity.z + gravity.z * 0.016f) * 0.999f;
                float px = p.position.x + vx * 0.016f;
                float py = p.position.y + vy * 0.016f;
                float pz = p.position.z + vz * 0.016f;
                if (py < 0) {
                    py = 0 - py;
                    vy = 0 - vy * 0.8f;
                    p.bounces++;
                }
                p.position.x = px; p.position.y = py; p.position.z = pz;
                p.velocity.x = vx; p.velocity.y = vy; p.velocity.z = vz;
            }
        }
        return items[ProjectileCount - 1].position.x;
    }

    static long state;

    static long next() {
        long value = state;
        value ^= value >>> 12;
        value ^= value << 25;
        value ^= value >>> 27;
        state = value;
        return value * 0x2545F4914F6CDD1DL;
    }

    // Числа без знака: сравнение со сдвигом на 2^31.
    static boolean less(int a, int b) {
        return (a ^ 0x80000000) < (b ^ 0x80000000);
    }

    static void siftDown(int[] values, int start, int end) {
        int placed = values[start];
        int hole = start;
        int lastWithTwo = (end - 1) / 2;
        while (hole < lastWithTwo) {
            int child = hole * 2 + 1;
            if (less(values[child], values[child + 1])) child++;
            values[hole] = values[child];
            hole = child;
        }
        if (end % 2 == 0 && hole == (end - 2) / 2) {
            values[hole] = values[end - 1];
            hole = end - 1;
        }
        while (hole > start) {
            int parent = (hole - 1) / 2;
            if (!less(values[parent], placed)) break;
            values[hole] = values[parent];
            hole = parent;
        }
        values[hole] = placed;
    }

    static void sort(int[] values) {
        int count = values.length;
        if (count < 2) return;
        for (int start = count / 2; start > 0;) siftDown(values, --start, count);
        for (int end = count; end > 1;) {
            end--;
            int largest = values[0];
            values[0] = values[end];
            values[end] = largest;
            siftDown(values, 0, end);
        }
    }

    static long sorting() {
        int[] numbers = new int[100000];
        state = 12345;
        for (int i = 0; i < numbers.length; i++) numbers[i] = (int) (next() >>> 32);
        sort(numbers);
        return Integer.toUnsignedLong(numbers[50000]);
    }

    static final int[] CrcTable = new int[256];

    static long checksums() {
        byte[] data = new byte[262144];
        state = 7;
        for (int i = 0; i < data.length; i++) {
            long word = Long.remainderUnsigned(next(), 16);
            data[i] = (byte) (word < 3 ? 32 : 97 + word);
        }
        int low = 1, high = 0;
        for (int start = 0; start < data.length;) {
            int end = Math.min(start + 5552, data.length);
            for (int i = start; i < end; i++) {
                low += data[i] & 0xFF;
                high += low;
            }
            low = Integer.remainderUnsigned(low, 65521);
            high = Integer.remainderUnsigned(high, 65521);
            start = end;
        }
        int crc = 0xFFFFFFFF;
        for (byte b : data) crc = CrcTable[(crc ^ (b & 0xFF)) & 0xFF] ^ (crc >>> 8);
        return Integer.toUnsignedLong(((high << 16) | low) + (crc ^ 0xFFFFFFFF));
    }

    static void measure(String name, LongSupplier run) {
        double[] times = new double[1000];
        int runs = 0;
        long began = System.nanoTime();
        long answer = 0;
        // Сначала прогрев: JIT переводит горячий код в машинный.
        for (int i = 0; i < 20; i++) answer = run.getAsLong();
        while (runs < 1000 && (runs < 10 || System.nanoTime() - began < 1_000_000_000L)) {
            long start = System.nanoTime();
            answer = run.getAsLong();
            times[runs++] = (System.nanoTime() - start) / 1e6;
        }
        Arrays.sort(times, 0, runs);
        System.out.printf("%s %.3f %.3f %d%n", name, times[0], times[runs / 2], answer);
    }

    public static void main(String[] arguments) {
        for (int n = 0; n < 256; n++) {
            int c = n;
            for (int k = 0; k < 8; k++) c = (c & 1) != 0 ? 0xEDB88320 ^ (c >>> 1) : c >>> 1;
            CrcTable[n] = c;
        }
        measure("Mandelbrot", Compare::mandelbrot);
        measure("Projectiles", () -> Integer.toUnsignedLong(Float.floatToRawIntBits(projectiles())));
        measure("Sorting", Compare::sorting);
        measure("Checksums", Compare::checksums);
    }
}
