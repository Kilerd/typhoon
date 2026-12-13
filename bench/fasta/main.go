// fasta: the Benchmarks Game DNA sequence generator. Generates three FASTA
// sections wrapped at 60 characters per line: a repeated ALU sequence
// (2 * N nucleotides) and two random sequences (3 * N IUB ambiguity codes,
// 5 * N Homo sapiens frequencies) driven by a linear congruential generator
// and cumulative probability tables.
//
// Single-threaded, buffered line-oriented stdout via bufio.Writer. Must stay
// structurally identical to main.ty (DESIGN 7.2): same generator, same
// linear-scan cumulative picker, same reusable 60-element slice of one-letter
// strings joined per line and buffered line output.
package main

import (
	"bufio"
	"os"
	"strings"
)

const N int = 10000000

const lineLength int = 60

const (
	IM  int     = 139968
	IA  int     = 3877
	IC  int     = 29573
	IMF float64 = 139968.0
)

const alu string = "GGCCGGGCGCGGTGGCTCACGCCTGTAATCCCAGCACTTTGGGAGGCCGAGGCGGGCGGATCACCTGAGGTCAGGAGTTCGAGACCAGCCTGGCCAACATGGTGAAACCCCGTCTCTACTAAAAATACAAAAATTAGCCGGGCGTGGTGGCGCGCGCCTGTAATCCCAGCTACTCGGGAGGCTGAGGCAGGAGAATCGCTTGAACCCGGGAGGCGGAGGTTGCAGTGAGCCGAGATCGCGCCACTGCACTCCAGCCTGGGCGACAGAGCGAGACTCCGTCTCAAAAA"

// Lcg is fasta's linear congruential generator: Next is random(1.0).
type Lcg struct {
	last int
}

func (r *Lcg) Next() float64 {
	r.last = (r.last*IA + IC) % IM
	return float64(r.last) / IMF
}

func makeCumulative(probabilities []float64) []float64 {
	cumulative := []float64{}
	acc := 0.0
	for _, p := range probabilities {
		acc = acc + p
		cumulative = append(cumulative, acc)
	}
	return cumulative
}

// pick returns the first symbol whose cumulative probability exceeds r,
// else the last.
func pick(cumulative []float64, r float64) int {
	for i := 0; i < len(cumulative); i++ {
		if r < cumulative[i] {
			return i
		}
	}
	return len(cumulative) - 1
}

func writeLine(w *bufio.Writer, line string) {
	_, _ = w.WriteString(line)
	_ = w.WriteByte('\n')
}

func repeatFasta(w *bufio.Writer, header string, seq string, n int) {
	writeLine(w, header)
	m := len(seq)
	extended := seq + seq
	pos := 0
	remaining := n
	for remaining > 0 {
		chunk := lineLength
		if remaining < chunk {
			chunk = remaining
		}
		writeLine(w, extended[pos:pos+chunk])
		pos = pos + chunk
		if pos >= m {
			pos = pos - m
		}
		remaining = remaining - chunk
	}
}

func randomFasta(
	w *bufio.Writer,
	header string,
	letters []string,
	probabilities []float64,
	rng *Lcg,
	n int,
) {
	writeLine(w, header)
	cumulative := makeCumulative(probabilities)
	line := make([]string, lineLength)
	remaining := n
	for remaining >= lineLength {
		for i := 0; i < lineLength; i++ {
			line[i] = letters[pick(cumulative, rng.Next())]
		}
		writeLine(w, strings.Join(line, ""))
		remaining = remaining - lineLength
	}
	if remaining > 0 {
		tail := []string{}
		for i := 0; i < remaining; i++ {
			tail = append(tail, letters[pick(cumulative, rng.Next())])
		}
		writeLine(w, strings.Join(tail, ""))
	}
}

func main() {
	w := bufio.NewWriterSize(os.Stdout, 64*1024)
	defer w.Flush()

	repeatFasta(w, ">ONE Homo sapiens alu", alu, 2*N)

	rng := &Lcg{last: 42}
	iubLetters := []string{
		"a", "c", "g", "t",
		"B", "D", "H", "K", "M", "N", "R", "S", "V", "W", "Y",
	}
	iubProbs := []float64{
		0.27, 0.12, 0.12, 0.27,
		0.02, 0.02, 0.02, 0.02, 0.02, 0.02, 0.02, 0.02, 0.02, 0.02, 0.02,
	}
	randomFasta(w, ">TWO IUB ambiguity codes", iubLetters, iubProbs, rng, 3*N)

	hsLetters := []string{"a", "c", "g", "t"}
	hsProbs := []float64{
		0.3029549426680,
		0.1979883004921,
		0.1975473066391,
		0.3015094502008,
	}
	randomFasta(w, ">THREE Homo sapiens frequency", hsLetters, hsProbs, rng, 5*N)
}
