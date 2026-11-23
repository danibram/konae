package export_wit_world

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"

	"gopkg.in/validator.v2"
)

type orderInput struct {
	ID       int `json:"id" validate:"min=1,max=1000"`
	Quantity int `json:"quantity" validate:"min=1,max=1000"`
}

type order struct {
	ID       int `json:"id"`
	Quantity int `json:"quantity"`
}

type mutationResult struct {
	Changes      int  `json:"changes"`
	LastInsertID *int `json:"lastInsertId"`
}

func callAction[Input, Result any](ctx context.Context, name string, input Input) (Result, error) {
	var result Result
	if err := ctx.Err(); err != nil {
		return result, err
	}
	args, err := json.Marshal(struct {
		Name  string `json:"name"`
		Input Input  `json:"input"`
	}{name, input})
	if err != nil {
		return result, err
	}
	var reply struct {
		OK  Result `json:"Ok"`
		Err string `json:"Err"`
	}
	if err := json.Unmarshal([]byte(callHost(string(args))), &reply); err != nil {
		return result, err
	}
	if err := ctx.Err(); err != nil {
		return result, err
	}
	if reply.Err != "" {
		return result, errors.New(reply.Err)
	}
	return reply.OK, nil
}

var handler http.Handler = http.HandlerFunc(orders)

func orders(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	if r.Method == http.MethodPost {
		var input orderInput
		decoder := json.NewDecoder(r.Body)
		decoder.DisallowUnknownFields()
		if decoder.Decode(&input) != nil || decoder.Decode(new(any)) != io.EOF || validator.Validate(input) != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid_input"})
			return
		}
		action := "orders.update"
		if strings.HasSuffix(r.URL.Path, "/create") {
			action = "orders.create"
		}
		if _, err := callAction[orderInput, mutationResult](ctx, action, input); err != nil {
			failHandler()
			return
		}
		if strings.HasSuffix(r.URL.Path, "/spin") {
			Spin()
		}
	}
	rows, err := callAction[struct{}, []order](ctx, "orders.read", struct{}{})
	if err != nil {
		failHandler()
		return
	}
	writeJSON(w, http.StatusOK, rows)
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.NewEncoder(w).Encode(value); err != nil {
		failHandler()
	}
}
