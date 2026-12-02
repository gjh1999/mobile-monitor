package api

import (
	"errors"
	"io"
	"net/http"
	"strconv"

	"lanxi/server/internal/protocol"
)

func (s *Server) handleUploadObject(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	_, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	hash := r.PathValue("sha256")
	if err := protocol.ValidateSHA256(hash); err != nil {
		writeBadRequest(w, workspaceID, err.Message)
		return
	}
	if r.ContentLength < 0 {
		writeBadRequest(w, workspaceID, "Content-Length is required for object uploads.")
		return
	}
	if r.ContentLength > s.opts.MaxObjectBytes {
		writeBadRequest(w, workspaceID, "Object exceeds the configured maximum size.")
		return
	}
	body := http.MaxBytesReader(w, r.Body, s.opts.MaxObjectBytes)
	created, err := s.store.PutObject(r.Context(), workspace.ID, hash, r.ContentLength, body, s.now())
	if err != nil {
		var maxErr *http.MaxBytesError
		if err.Cause != nil && errors.As(err.Cause, &maxErr) {
			writeBadRequest(w, workspaceID, "Object exceeds the configured maximum size.")
			return
		}
		s.writeStoreError(w, workspaceID, err)
		return
	}
	status := http.StatusOK
	statusText := "existing"
	if created {
		status = http.StatusCreated
		statusText = "created"
	}
	writeJSON(w, status, map[string]any{
		"sha256":  hash,
		"size":    r.ContentLength,
		"status":  statusText,
		"durable": true,
	})
}

func (s *Server) handleDownloadObject(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	_, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	hash := r.PathValue("sha256")
	if err := protocol.ValidateSHA256(hash); err != nil {
		writeBadRequest(w, workspaceID, err.Message)
		return
	}
	file, size, err := s.store.GetObject(r.Context(), workspace.ID, hash)
	if err != nil {
		if err.Code == "object_expired" {
			snapshot, snapErr := s.store.SnapshotAtHead(r.Context(), workspace.ID, s.now(), s.opts.SnapshotRetention)
			if snapErr == nil {
				err.Details["snapshot"] = snapshot
			} else {
				s.opts.Logger.Error("failed to attach snapshot to object_expired", "workspace", workspaceID, "error", snapErr)
			}
		}
		s.writeStoreError(w, workspaceID, err)
		return
	}
	defer file.Close()
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	w.Header().Set("ETag", `"`+hash+`"`)
	w.WriteHeader(http.StatusOK)
	if _, copyErr := io.Copy(w, file); copyErr != nil {
		s.opts.Logger.Warn("object download interrupted", "workspace", workspaceID, "sha256", hash, "error", copyErr)
	}
}

func (s *Server) handleFileOperation(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.FileOperationRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(); validation != nil {
		writeBadRequest(w, workspaceID, validation.Message)
		return
	}
	digest := protocol.RequestDigest(workspace.ID, device.ID, request.Branch, request.OperationID, request.Operation)

	if s.opts.FaultAfterObjectBeforeTx {
		s.crash("after_object_before_tx")
	}
	result, err := s.store.SubmitOperation(r.Context(), workspace.ID, device, &request, digest, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	if s.opts.FaultAfterCommitBeforeResponse {
		s.crash("after_commit_before_response")
	}
	writeJSON(w, http.StatusOK, protocol.FileOperationResponse{
		OperationID: request.OperationID,
		Replayed:    result.Replayed,
		Receipt:     result.Receipt,
	})
}

func (s *Server) handleReceipt(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	_, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	operationID := r.PathValue("operationID")
	if operationID == "" {
		writeBadRequest(w, workspaceID, "operation_id is required.")
		return
	}
	receipt, err := s.store.GetReceipt(r.Context(), workspace.ID, operationID)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, receipt)
}

func (s *Server) handleEvents(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	_, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	query := r.URL.Query()
	stream := query.Get("stream")
	if stream == "" {
		writeBadRequest(w, workspaceID, "stream is required.")
		return
	}
	afterSeq, err := parseInt64(query.Get("after_seq"), 0)
	if err != nil {
		writeBadRequest(w, workspaceID, "after_seq must be an integer.")
		return
	}
	limit64, err := parseInt64(query.Get("limit"), 0)
	if err != nil {
		writeBadRequest(w, workspaceID, "limit must be an integer.")
		return
	}
	response, storeErr := s.store.ListEvents(r.Context(), workspace.ID, stream, afterSeq, int(limit64), s.now(), s.opts.SnapshotRetention)
	if storeErr != nil {
		s.writeStoreError(w, workspaceID, storeErr)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func (s *Server) handleAck(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.AckRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if request.Stream == "" {
		writeBadRequest(w, workspaceID, "stream is required.")
		return
	}
	response, err := s.store.Ack(r.Context(), workspace.ID, device.ID, request.Stream, request.LastAckSeq, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func (s *Server) handleLeaseAcquire(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.AcquireRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if request.Branch == "" {
		writeBadRequest(w, workspaceID, "branch is required.")
		return
	}
	response, err := s.store.AcquireLease(r.Context(), workspace.ID, device, request, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func (s *Server) handleLeaseRenew(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.LeaseRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if request.LeaseID == "" {
		writeBadRequest(w, workspaceID, "lease_id is required.")
		return
	}
	response, err := s.store.RenewLease(r.Context(), workspace.ID, device, request, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func (s *Server) handleLeaseRelease(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.LeaseRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if request.LeaseID == "" {
		writeBadRequest(w, workspaceID, "lease_id is required.")
		return
	}
	response, err := s.store.ReleaseLease(r.Context(), workspace.ID, device, request, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func (s *Server) handleManifest(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	_, workspace, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	query := r.URL.Query()
	response, err := s.store.Manifest(
		r.Context(),
		workspace.ID,
		workspace.Branch,
		query.Get("snapshot_id"),
		query.Get("cursor"),
		s.opts.ManifestPageSize,
		s.now(),
		s.opts.SnapshotRetention,
	)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func parseInt64(raw string, fallback int64) (int64, error) {
	if raw == "" {
		return fallback, nil
	}
	return strconv.ParseInt(raw, 10, 64)
}
