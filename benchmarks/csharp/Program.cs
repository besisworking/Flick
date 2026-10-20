// Тот же алгоритм, что engine.math.SumOfSquares во Flick:
// сумма квадратов чисел от 1 до limit (без limit).
//
// Запуск:  dotnet run -c Release -- 1000000
//
// Две версии:
//  - Checked:   с проверкой переполнения, как во Flick (честное сравнение);
//  - Unchecked: без проверок, как C# пишут обычно (переполнение молча даёт мусор).
// Каждая версия выполняется много раз; печатается лучшее время после «разогрева»,
// потому что .NET компилирует код во время работы и первые вызовы медленнее.

using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;

long limit = args.Length > 0 ? long.Parse(args[0]) : 1_000_000;

Measure("C# checked  ", () => Checked(limit));
Measure("C# unchecked", () => Unchecked(limit));

static void Measure(string name, Func<long> function)
{
    long result = 0;
    double best = double.MaxValue;
    for (int run = 0; run < 50; run++)
    {
        var stopwatch = Stopwatch.StartNew();
        result = function();
        stopwatch.Stop();
        best = Math.Min(best, stopwatch.Elapsed.TotalMilliseconds);
    }
    Console.WriteLine($"{name}: {result}, best of 50 runs: {best:F3} ms");
}

[MethodImpl(MethodImplOptions.NoInlining)]
static long Checked(long limit)
{
    long total = 0;
    for (long number = 1; number < limit; number++)
    {
        total = checked(total + number * number);
    }
    return total;
}

[MethodImpl(MethodImplOptions.NoInlining)]
static long Unchecked(long limit)
{
    long total = 0;
    for (long number = 1; number < limit; number++)
    {
        total = unchecked(total + number * number);
    }
    return total;
}
