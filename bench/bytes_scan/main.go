// bytes_scan: lexer-style byte scanning and buffer operations (RFC-0009 4.15, 7).
//
// Exercises four workloads in one deterministic program:
// 1. Scanning by index (`for i := 0; i < n; i++`) classifying ASCII tokens.
// 2. Byte-at-a-time `append` into fresh slices (growth from capacity 0).
// 3. `append` of `string` bytes into a reused slice (`buf = buf[:0]`).
// 4. Repeated `bytes.Index(buf, delim)` on a growing framing buffer.
//
// Must stay structurally identical to main.ty (DESIGN 7.2).
package main

import (
	"bytes"
	"fmt"
)

const (
	scanLines    = 8192
	scanRounds   = 600
	appendBufs   = 20000
	appendLen    = 4096
	extendRounds = 10000
	extendLines  = 100
	findFrames   = 20000
)

func buildSource() []byte {
	var buf []byte
	for i := 0; i < scanLines; i++ {
		if i%3 == 0 {
			buf = append(buf, "{\"id\":12345,\"name\":\"typhoon_lexer\",\"ok\":true,\"val\":9876}\r\n"...)
		} else if i%3 == 1 {
			buf = append(buf, "GET /api/v1/items?limit=50&offset=100 HTTP/1.1\r\nHost: local\r\n"...)
		} else {
			buf = append(buf, "Content-Type: application/json; charset=utf-8\r\nX-Count: 42\r\n"...)
		}
	}
	return buf
}

func scanTokens(buf []byte) int {
	n := len(buf)
	tokens := 0
	checksum := 0
	inWord := false
	for i := 0; i < n; i++ {
		c := int(buf[i])
		isAlnum := (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c == 95
		if isAlnum {
			if !inWord {
				tokens++
				inWord = true
			}
			checksum += c
		} else {
			inWord = false
			if c == 123 || c == 125 || c == 58 || c == 44 || c == 34 {
				tokens++
			}
		}
	}
	return tokens*31 + checksum
}

func benchAppend() int {
	total := 0
	for r := 0; r < appendBufs; r++ {
		var b []byte
		base := r % 251
		for i := 0; i < appendLen; i++ {
			b = append(b, byte((base+i)%256))
		}
		total += int(b[0]) + int(b[appendLen-1]) + len(b)
	}
	return total
}

func benchExtendStr() int {
	var out []byte
	total := 0
	for r := 0; r < extendRounds; r++ {
		out = out[:0]
		for i := 0; i < extendLines; i++ {
			out = append(out, "HTTP/1.1 200 OK\r\n"...)
			out = append(out, "Content-Type: application/json\r\n"...)
			out = append(out, "Connection: keep-alive\r\n"...)
			if (r+i)%2 == 0 {
				out = append(out, "X-Trace: alpha-beta-gamma\r\n\r\n"...)
			} else {
				out = append(out, "X-Trace: delta-epsilon-zeta\r\n\r\n"...)
			}
		}
		total += len(out) + int(out[0]) + int(out[len(out)-1])
	}
	return total
}

var delim = []byte("\r\n\r\n")

func benchFind() int {
	total := 0
	var buf []byte
	for f := 0; f < findFrames; f++ {
		buf = buf[:0]
		found := -1
		for step := 0; step < 20; step++ {
			if step == 18 {
				buf = append(buf, "End: 1\r\n\r\nBODY_TAIL"...)
			} else if (f+step)%2 == 0 {
				buf = append(buf, "X-Header-One: value-0123456789\r\n"...)
			} else {
				buf = append(buf, "X-Header-Two: abcdefghijklmnop\r\n"...)
			}
			pos := bytes.Index(buf, delim)
			if pos >= 0 {
				found = pos
				rest := make([]byte, len(buf)-(pos+4))
				copy(rest, buf[pos+4:])
				buf = rest
				break
			}
		}
		total += found + len(buf)
	}
	return total
}

func main() {
	src := buildSource()
	scanAcc := 0
	for r := 0; r < scanRounds; r++ {
		scanAcc += scanTokens(src)
	}
	appAcc := benchAppend()
	extAcc := benchExtendStr()
	findAcc := benchFind()
	fmt.Printf("%d %d %d %d %d\n", len(src), scanAcc, appAcc, extAcc, findAcc)
}
