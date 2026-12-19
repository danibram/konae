package export_wit_world

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"

	types "go.bytecodealliance.org/pkg/wit/types"
	host "wit_component/konae_worker_host"
)

const chunkSize = 64 * 1024
const emptyReply = `{"status":500,"headers":[],"body":""}`

type requestEnvelope struct {
	URL     string
	Method  string
	Headers [][2]string
}

type responseEnvelope struct {
	Status  int         `json:"status"`
	Headers [][2]string `json:"headers"`
	Body    string      `json:"body"`
}

func Handle(input string, limit uint32) string {
	var admitted requestEnvelope
	if err := json.Unmarshal([]byte(input), &admitted); err != nil {
		failHandler()
		return emptyReply
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	var body io.Reader
	if admitted.Method == http.MethodPost {
		body = &requestBody{}
	}
	req, err := http.NewRequestWithContext(ctx, admitted.Method, admitted.URL, body)
	if err != nil {
		failHandler()
		return emptyReply
	}
	for _, header := range admitted.Headers {
		req.Header.Add(header[0], header[1])
	}

	reply := &responseWriter{
		header: http.Header{},
		limit:  limit,
	}
	handler.ServeHTTP(reply, req)
	reply.WriteHeader(http.StatusOK)
	meta, err := json.Marshal(reply.envelope)
	if err != nil {
		failHandler()
		return emptyReply
	}
	return string(meta)
}

func HasShutdown() bool { return false }
func Shutdown()         {}
func Spin() {
	for {
	}
}

func callHost(args string) string { return host.OpWorkerCall(args) }
func failHandler()                { host.OpWorkerFailure("handler_error", types.None[string]()) }

type requestBody struct {
	chunk []byte
	done  bool
}

func (body *requestBody) Read(buffer []byte) (int, error) {
	if len(buffer) == 0 {
		return 0, nil
	}
	if body.done {
		return 0, io.EOF
	}
	if len(body.chunk) == 0 {
		body.chunk = host.OpWorkerBodyRead()
		if len(body.chunk) == 0 {
			body.done = true
			return 0, io.EOF
		}
	}
	count := copy(buffer, body.chunk)
	body.chunk = body.chunk[count:]
	return count, nil
}

type responseWriter struct {
	header   http.Header
	envelope responseEnvelope
	limit    uint32
	failed   bool
}

func (w *responseWriter) Header() http.Header { return w.header }

func (w *responseWriter) WriteHeader(status int) {
	if w.envelope.Status != 0 {
		return
	}
	w.envelope.Status = status
	w.envelope.Headers = make([][2]string, 0)
	var size int
	for name, values := range w.header {
		name = strings.ToLower(name)
		for _, value := range values {
			size += len(name) + len(value)
			if size > 16*1024 || len(w.envelope.Headers) == 128 {
				w.refuseSize()
				return
			}
			w.envelope.Headers = append(w.envelope.Headers, [2]string{name, value})
		}
	}
}

func (w *responseWriter) Write(body []byte) (int, error) {
	w.WriteHeader(http.StatusOK)
	if w.failed || uint64(len(body)) > uint64(w.limit) {
		return 0, w.refuseSize()
	}
	w.limit -= uint32(len(body))
	var sent int
	for len(body) != 0 {
		size := min(chunkSize, len(body))
		if !host.OpWorkerResponseChunk(body[:size]) {
			return sent, w.refuseSize()
		}
		sent += size
		body = body[size:]
	}
	return sent, nil
}

func (w *responseWriter) refuseSize() error {
	w.failed = true
	host.OpWorkerFailure("response_too_large", types.None[string]())
	return errors.New("response_too_large")
}
