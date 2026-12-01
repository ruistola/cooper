package main

import (
	"fmt"
	"strings"
)

type Vec3 struct{ x, y, z float64 }

func vec(x, y, z float64) *Vec3 { return &Vec3{x, y, z} }

func add(a, b *Vec3) *Vec3 { return vec(a.x+b.x, a.y+b.y, a.z+b.z) }

func scale(a *Vec3, k float64) *Vec3 { return vec(a.x*k, a.y*k, a.z*k) }

func cross(a, b *Vec3) *Vec3 {
	return vec(a.y*b.z-a.z*b.y, a.z*b.x-a.x*b.z, a.x*b.y-a.y*b.x)
}

func dot(a, b *Vec3) float64 { return a.x*b.x + a.y*b.y + a.z*b.z }

type Token struct {
	kind              int32
	start, end, value int64
}

type Lexer struct {
	text string
	at   int64
}

func isDigit(b byte) bool  { return b >= '0' && b <= '9' }
func isLetter(b byte) bool { return b >= 'a' && b <= 'z' }

func (l *Lexer) next() *Token {
	n := int64(len(l.text))
	for l.at < n && l.text[l.at] == ' ' {
		l.at++
	}
	t := &Token{}
	t.start = l.at
	if l.at >= n {
		return t
	}
	b := l.text[l.at]
	if isDigit(b) {
		t.kind = 1
		for l.at < n && isDigit(l.text[l.at]) {
			t.value = t.value*10 + int64(l.text[l.at]-'0')
			l.at++
		}
	} else if isLetter(b) {
		t.kind = 2
		for l.at < n && isLetter(l.text[l.at]) {
			l.at++
		}
	} else {
		t.kind = 3
		l.at++
	}
	t.end = l.at
	return t
}

func main() {
	sum := 0.0
	for i := 0; i < 20000000; i++ {
		p := vec(float64(i%100), 1.0, 2.0)
		q := add(p, scale(p, 0.5))
		sum += dot(cross(p, q), q) + dot(p, q)
	}
	fmt.Printf("vectors: %v\n", sum)

	var b strings.Builder
	for i := 0; i < 100000; i++ {
		fmt.Fprintf(&b, "let x%d = %d * (y + %d); ", i%7, i, i%13)
	}
	text := b.String()
	counts := [4]int64{}
	var total int64
	for round := 0; round < 20; round++ {
		lexer := &Lexer{text: text}
		for {
			t := lexer.next()
			counts[t.kind]++
			total += t.value + t.end - t.start
			if t.kind == 0 {
				break
			}
		}
	}
	fmt.Printf("tokens: %d numbers, %d names, %d punctuation, %d\n", counts[1], counts[2], counts[3], total)
}
