// Interop peer for the NexusAI QUIC/HTTP3 client (2026-11-16): an
// independent HTTP/3 implementation (quic-go) for tests/quic_interop.rs and
// the QEMU scenario tools/qemu_harness/scenarios/http3.py.
// Usage: h3_test_server -addr 127.0.0.1:4433 [-retry]
package main

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"flag"
	"fmt"
	"log"
	"math/big"
	"net"
	"net/http"
	"strings"
	"time"

	"github.com/quic-go/quic-go"
	"github.com/quic-go/quic-go/http3"
)

func cert() tls.Certificate {
	key, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: "localhost"},
		DNSNames:     []string{"localhost"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
	}
	der, _ := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	return tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key}
}

func main() {
	addr := flag.String("addr", "127.0.0.1:4433", "listen address")
	retry := flag.Bool("retry", false, "force a Retry on every connection")
	flag.Parse()

	mux := http.NewServeMux()
	mux.HandleFunc("/hello", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("content-type", "text/plain")
		w.Header().Set("x-proto", r.Proto)
		fmt.Fprintf(w, "hello from quic-go %s %s\n", r.Method, r.URL.Path)
	})
	mux.HandleFunc("/big", func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte(strings.Repeat("0123456789abcdef", 16384))) // 256 KiB
	})
	mux.HandleFunc("/echo", func(w http.ResponseWriter, r *http.Request) {
		b := make([]byte, 1<<20)
		n, _ := r.Body.Read(b)
		w.Write(b[:n])
	})

	udp, err := net.ListenPacket("udp", *addr)
	if err != nil {
		log.Fatal(err)
	}
	tr := &quic.Transport{Conn: udp}
	if *retry {
		tr.VerifySourceAddress = func(net.Addr) bool { return true }
	}
	c := cert()
	leaf := sha256.Sum256(c.Certificate[0])
	tlsConf := http3.ConfigureTLSConfig(&tls.Config{Certificates: []tls.Certificate{c}})
	ln, err := tr.ListenEarly(tlsConf, &quic.Config{})
	if err != nil {
		log.Fatal(err)
	}
	// The scenario pins this hash (server-pin add) to prove pinning applies
	// over QUIC exactly as over TCP.
	fmt.Printf("listening on %s retry=%v leaf-sha256=%s\n", udp.LocalAddr(), *retry, hex.EncodeToString(leaf[:]))
	srv := &http3.Server{Handler: mux}
	log.Fatal(srv.ServeListener(ln))
}
