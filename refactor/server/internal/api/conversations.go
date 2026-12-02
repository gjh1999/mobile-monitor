package api

import (
	"net/http"

	"lanxi/server/internal/protocol"
)

// handleConversationEvent appends one mirror event for the authenticated
// source device. The same source event ID and payload returns the original
// receipt; a different payload is rejected with 409.
func (s *Server) handleConversationEvent(w http.ResponseWriter, r *http.Request) {
	var request protocol.ConversationEventRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(); validation != nil {
		writeBadRequest(w, request.WorkspaceID, validation.Message)
		return
	}
	device, _, ok := s.authenticate(w, r, request.WorkspaceID)
	if !ok {
		return
	}
	digest := protocol.ConversationEventDigest(request)
	now := s.now()
	sample := request.WorkspaceID == s.opts.DiagnosticWorkspace && now.Before(s.opts.DiagnosticUntil)
	result, err := s.store.AppendConversationEvent(r.Context(), device, &request, digest, now, sample)
	if err != nil {
		s.writeStoreError(w, request.WorkspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, protocol.ConversationEventResponse{
		ThreadID:      request.ThreadID,
		SourceEventID: request.SourceEventID,
		Replayed:      result.Replayed,
		Event:         result.Event,
	})
}

// handleConversationList returns active projections and all tombstones.
func (s *Server) handleConversationList(w http.ResponseWriter, r *http.Request) {
	workspaceID, ok := s.conversationQueryWorkspace(w, r)
	if !ok {
		return
	}
	if _, _, ok := s.authenticate(w, r, workspaceID); !ok {
		return
	}
	response, err := s.store.ListConversations(r.Context(), workspaceID)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

// handleConversationDetail returns one active thread projection.
func (s *Server) handleConversationDetail(w http.ResponseWriter, r *http.Request) {
	workspaceID, ok := s.conversationQueryWorkspace(w, r)
	if !ok {
		return
	}
	if _, _, ok := s.authenticate(w, r, workspaceID); !ok {
		return
	}
	threadID := r.PathValue("threadID")
	response, err := s.store.GetConversation(r.Context(), workspaceID, threadID)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

// handleConversationEvents returns a continuous event page for one thread.
func (s *Server) handleConversationEvents(w http.ResponseWriter, r *http.Request) {
	workspaceID, ok := s.conversationQueryWorkspace(w, r)
	if !ok {
		return
	}
	if _, _, ok := s.authenticate(w, r, workspaceID); !ok {
		return
	}
	query := r.URL.Query()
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
	response, storeErr := s.store.ListConversationEvents(
		r.Context(), workspaceID, r.PathValue("threadID"), afterSeq, int(limit64),
	)
	if storeErr != nil {
		s.writeStoreError(w, workspaceID, storeErr)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

// handleConversationDeletion atomically verifies the target summary and
// commits the tombstone.
func (s *Server) handleConversationDeletion(w http.ResponseWriter, r *http.Request) {
	threadID := r.PathValue("threadID")
	var request protocol.ConversationDeletionRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(threadID); validation != nil {
		writeBadRequest(w, request.WorkspaceID, validation.Message)
		return
	}
	device, _, ok := s.authenticate(w, r, request.WorkspaceID)
	if !ok {
		return
	}
	digest := protocol.ConversationDeletionDigest(request.WorkspaceID, threadID, request)
	result, err := s.store.DeleteConversation(r.Context(), device, request.WorkspaceID, threadID, &request, digest, s.now())
	if err != nil {
		s.writeStoreError(w, request.WorkspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, protocol.ConversationDeletionResponse{
		WorkspaceID: request.WorkspaceID,
		ThreadID:    threadID,
		DeletionID:  request.DeletionID,
		Replayed:    result.Replayed,
		Deletion:    result.Deletion,
	})
}

// handleConversationDeletionAck stores one idempotent device receipt.
func (s *Server) handleConversationDeletionAck(w http.ResponseWriter, r *http.Request) {
	var request protocol.DeletionAckRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := protocol.ValidateIdentifier("workspace_id", request.WorkspaceID); validation != nil {
		writeBadRequest(w, request.WorkspaceID, validation.Message)
		return
	}
	device, _, ok := s.authenticate(w, r, request.WorkspaceID)
	if !ok {
		return
	}
	response, err := s.store.AckConversationDeletion(
		r.Context(), device, request.WorkspaceID,
		r.PathValue("threadID"), r.PathValue("deletionID"), s.now(),
	)
	if err != nil {
		s.writeStoreError(w, request.WorkspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

// handleConversationDeletionProgress returns the tombstone and per-device
// cleanup progress.
func (s *Server) handleConversationDeletionProgress(w http.ResponseWriter, r *http.Request) {
	workspaceID, ok := s.conversationQueryWorkspace(w, r)
	if !ok {
		return
	}
	if _, _, ok := s.authenticate(w, r, workspaceID); !ok {
		return
	}
	response, err := s.store.GetConversationDeletion(
		r.Context(), workspaceID, r.PathValue("threadID"), r.PathValue("deletionID"),
	)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, response)
}

func (s *Server) conversationQueryWorkspace(w http.ResponseWriter, r *http.Request) (string, bool) {
	workspaceID := r.URL.Query().Get("workspace_id")
	if validation := protocol.ValidateIdentifier("workspace_id", workspaceID); validation != nil {
		writeBadRequest(w, workspaceID, validation.Message)
		return "", false
	}
	return workspaceID, true
}
