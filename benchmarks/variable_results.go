package main

import (
	"fmt"
	"strconv"
)

func digits(n int64) []int64 {
	var out []int64
	for m := n; m > 0; m /= 10 {
		out = append(out, m%10)
	}
	return out
}

func label(i int64) string { return "item " + strconv.FormatInt(i, 10) }

func adder(k int64) func(int64) int64 { return func(x int64) int64 { return x + k } }

func main() {
	var total int64
	for i := int64(0); i < 10000000; i++ {
		for _, d := range digits(i + 1000000) {
			total += d
		}
		total += int64(len(label(i)))
		total += adder(i)(1)
	}
	fmt.Println(total)
}
