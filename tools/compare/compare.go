// Те же четыре задачи, что в compare.flick (сравнение скорости, run.sh).
package main

import (
	"fmt"
	"math"
	"sort"
	"time"
)

func escape(real, imaginary float32) uint32 {
	var x, y float32
	var count uint32
	for count < 64 && x*x+y*y <= 4.0 {
		next := x*x - y*y + real
		y = 2.0*x*y + imaginary
		x = next
		count++
	}
	return count
}

func mandelbrot() uint64 {
	var total uint64
	for row := 0; row < 384; row++ {
		imaginary := float32(row)/192.0 - 1.0
		for column := 0; column < 384; column++ {
			real := float32(column)/128.0 - 2.0
			total += uint64(escape(real, imaginary))
		}
	}
	return total
}

type vector3 struct{ x, y, z float32 }
type projectile struct {
	position, velocity vector3
	bounces            uint32
}

const projectileCount = 65536

func projectiles() float32 {
	items := make([]projectile, projectileCount)
	for i := range items {
		items[i] = projectile{vector3{0, 1, 0}, vector3{3, 9, 1.5}, 0}
	}
	gravity := vector3{0, -9.81, 0}
	for step := 0; step < 32; step++ {
		for i := range items {
			p := &items[i]
			velocity := vector3{
				float32(p.velocity.x+gravity.x*0.016) * 0.999,
				float32(p.velocity.y+gravity.y*0.016) * 0.999,
				float32(p.velocity.z+gravity.z*0.016) * 0.999,
			}
			position := vector3{
				p.position.x + float32(velocity.x*0.016),
				p.position.y + float32(velocity.y*0.016),
				p.position.z + float32(velocity.z*0.016),
			}
			if position.y < 0 {
				position.y = 0 - position.y
				velocity.y = 0 - float32(velocity.y*0.8)
				p.bounces++
			}
			p.position = position
			p.velocity = velocity
		}
	}
	return items[projectileCount-1].position.x
}

type random struct{ state uint64 }

func (r *random) next() uint64 {
	value := r.state
	value ^= value >> 12
	value ^= value << 25
	value ^= value >> 27
	r.state = value
	return value * 0x2545F4914F6CDD1D
}

func siftDown(values []uint32, start, end int) {
	placed := values[start]
	hole := start
	lastWithTwo := (end - 1) / 2
	for hole < lastWithTwo {
		child := hole*2 + 1
		if values[child] < values[child+1] {
			child++
		}
		values[hole] = values[child]
		hole = child
	}
	if end%2 == 0 && hole == (end-2)/2 {
		values[hole] = values[end-1]
		hole = end - 1
	}
	for hole > start {
		parent := (hole - 1) / 2
		if values[parent] >= placed {
			break
		}
		values[hole] = values[parent]
		hole = parent
	}
	values[hole] = placed
}

func heapSort(values []uint32) {
	count := len(values)
	if count < 2 {
		return
	}
	for start := count / 2; start > 0; {
		start--
		siftDown(values, start, count)
	}
	for end := count; end > 1; {
		end--
		values[0], values[end] = values[end], values[0]
		siftDown(values, 0, end)
	}
}

func sorting() uint32 {
	numbers := make([]uint32, 100000)
	r := random{12345}
	for i := range numbers {
		numbers[i] = uint32(r.next() >> 32)
	}
	heapSort(numbers)
	return numbers[50000]
}

var crcTable [256]uint32

func checksums() uint32 {
	data := make([]uint8, 262144)
	r := random{7}
	for i := range data {
		word := r.next() % 16
		if word < 3 {
			data[i] = 32
		} else {
			data[i] = uint8(97 + word)
		}
	}
	low, high := uint32(1), uint32(0)
	for start := 0; start < len(data); {
		end := start + 5552
		if end > len(data) {
			end = len(data)
		}
		for _, b := range data[start:end] {
			low += uint32(b)
			high += low
		}
		low %= 65521
		high %= 65521
		start = end
	}
	crc := uint32(0xFFFFFFFF)
	for _, b := range data {
		crc = crcTable[(crc^uint32(b))&0xFF] ^ crc>>8
	}
	return (high<<16 | low) + (crc ^ 0xFFFFFFFF)
}

func measure(name string, run func() uint64) {
	var times []float64
	began := time.Now()
	var answer uint64
	for len(times) < 1000 && (len(times) < 10 || time.Since(began).Seconds() < 1) {
		start := time.Now()
		answer = run()
		times = append(times, float64(time.Since(start).Nanoseconds())/1e6)
	}
	sort.Float64s(times)
	fmt.Printf("%s %.3f %.3f %d\n", name, times[0], times[len(times)/2], answer)
}

func main() {
	for n := range crcTable {
		c := uint32(n)
		for k := 0; k < 8; k++ {
			if c&1 != 0 {
				c = 0xEDB88320 ^ (c >> 1)
			} else {
				c >>= 1
			}
		}
		crcTable[n] = c
	}
	measure("Mandelbrot", mandelbrot)
	measure("Projectiles", func() uint64 { return uint64(math.Float32bits(projectiles())) })
	measure("Sorting", func() uint64 { return uint64(sorting()) })
	measure("Checksums", func() uint64 { return uint64(checksums()) })
}
