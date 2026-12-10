package main

import (
	"context"
	"errors"
	"log"
	"net"
)

const udpEchoPort = 5353

// startUDPEchoServer replies to each datagram with "echo:" followed by its payload.
func startUDPEchoServer() (shutdownFunc, error) {
	conn, err := net.ListenUDP("udp", &net.UDPAddr{Port: udpEchoPort})
	if err != nil {
		return nil, err
	}
	go func() {
		buf := make([]byte, 65535)
		for {
			n, addr, err := conn.ReadFromUDP(buf)
			if err != nil {
				if errors.Is(err, net.ErrClosed) {
					return
				}
				log.Printf("udp echo read failed: %v", err)
				continue
			}
			if _, err := conn.WriteToUDP(append([]byte("echo:"), buf[:n]...), addr); err != nil {
				log.Printf("udp echo write failed: %v", err)
			}
		}
	}()
	return func(context.Context) error { return conn.Close() }, nil
}
