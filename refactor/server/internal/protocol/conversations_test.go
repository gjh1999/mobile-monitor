package protocol

import "testing"

func TestContentSHA256KnownVectors(t *testing.T) {
	cases := map[string]string{
		"":    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
		"a":   "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
		"abc": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
	}
	for content, expected := range cases {
		if actual := ContentSHA256(content); actual != expected {
			t.Fatalf("ContentSHA256(%q) = %s, want %s", content, actual, expected)
		}
	}
}

func TestConversationEventDigestIsStableAndFieldSensitive(t *testing.T) {
	base := ConversationEventRequest{
		WorkspaceID:   "workspace_W",
		ThreadID:      "t1",
		SourceEventID: "src-1",
		TurnID:        "turn-1",
		ItemID:        "item-1",
		Kind:          ConversationKindMessage,
		Role:          "user",
		Content:       "hello",
		Status:        "confirmed",
		Timestamp:     1795350000,
	}
	digest := ConversationEventDigest(base)
	if again := ConversationEventDigest(base); again != digest {
		t.Fatalf("digest is not stable: %s vs %s", digest, again)
	}
	mutations := map[string]func(*ConversationEventRequest){
		"workspace":    func(r *ConversationEventRequest) { r.WorkspaceID = "workspace_X" },
		"thread":       func(r *ConversationEventRequest) { r.ThreadID = "t2" },
		"source event": func(r *ConversationEventRequest) { r.SourceEventID = "src-2" },
		"turn":         func(r *ConversationEventRequest) { r.TurnID = "turn-2" },
		"item":         func(r *ConversationEventRequest) { r.ItemID = "item-2" },
		"kind":         func(r *ConversationEventRequest) { r.Kind = ConversationKindToolResult },
		"role":         func(r *ConversationEventRequest) { r.Role = "assistant" },
		"content":      func(r *ConversationEventRequest) { r.Content = "hello!" },
		"status":       func(r *ConversationEventRequest) { r.Status = "unknown" },
		"timestamp":    func(r *ConversationEventRequest) { r.Timestamp++ },
	}
	for name, mutate := range mutations {
		changed := base
		mutate(&changed)
		if ConversationEventDigest(changed) == digest {
			t.Fatalf("changing %s did not change the digest", name)
		}
	}
}

func TestConversationEventValidation(t *testing.T) {
	valid := ConversationEventRequest{
		WorkspaceID:   "workspace_W",
		ThreadID:      "t1",
		SourceEventID: "src-1",
		TurnID:        "turn-1",
		ItemID:        "item-1",
		Kind:          ConversationKindMessage,
		Role:          "user",
		Content:       "hello",
		Status:        "confirmed",
		Timestamp:     1795350000,
	}
	for _, kind := range []string{
		ConversationKindMessage, ConversationKindToolCall, ConversationKindToolResult,
		ConversationKindApproval, ConversationKindTurnStatus,
	} {
		value := valid
		value.Kind = kind
		if err := value.Validate(); err != nil {
			t.Fatalf("kind %s should be valid: %v", kind, err)
		}
	}
	cases := map[string]func(*ConversationEventRequest){
		"missing workspace":  func(r *ConversationEventRequest) { r.WorkspaceID = "" },
		"missing thread":     func(r *ConversationEventRequest) { r.ThreadID = "" },
		"missing source":     func(r *ConversationEventRequest) { r.SourceEventID = "" },
		"missing turn":       func(r *ConversationEventRequest) { r.TurnID = "" },
		"missing item":       func(r *ConversationEventRequest) { r.ItemID = "" },
		"unknown kind":       func(r *ConversationEventRequest) { r.Kind = "raw_event" },
		"control in thread":  func(r *ConversationEventRequest) { r.ThreadID = "t1\nx" },
		"negative timestamp": func(r *ConversationEventRequest) { r.Timestamp = -1 },
	}
	for name, mutate := range cases {
		value := valid
		mutate(&value)
		if err := value.Validate(); err == nil {
			t.Fatalf("%s should be rejected", name)
		}
	}
	tooLong := valid
	tooLong.Content = string(make([]byte, MaxConversationContentBytes+1))
	if err := tooLong.Validate(); err == nil {
		t.Fatal("oversized content should be rejected")
	}
}

func TestConversationDeletionValidation(t *testing.T) {
	valid := ConversationDeletionRequest{
		WorkspaceID:    "workspace_W",
		DeletionID:     "del-1",
		SummarySHA256:  ContentSHA256("# summary"),
		TargetThreadID: "t2",
		TargetItemID:   "item-summary",
	}
	if err := valid.Validate("t1"); err != nil {
		t.Fatalf("valid deletion rejected: %v", err)
	}
	sameThread := valid
	sameThread.TargetThreadID = "t1"
	if err := sameThread.Validate("t1"); err == nil {
		t.Fatal("target equal to source should be rejected")
	}
	badHash := valid
	badHash.SummarySHA256 = "not-a-hash"
	if err := badHash.Validate("t1"); err == nil {
		t.Fatal("invalid summary hash should be rejected")
	}
	missingDeletion := valid
	missingDeletion.DeletionID = ""
	if err := missingDeletion.Validate("t1"); err == nil {
		t.Fatal("missing deletion_id should be rejected")
	}
}

func TestConversationDeletionDigestIsFieldSensitive(t *testing.T) {
	base := ConversationDeletionRequest{
		WorkspaceID:    "workspace_W",
		DeletionID:     "del-1",
		SummarySHA256:  ContentSHA256("# summary"),
		TargetThreadID: "t2",
		TargetItemID:   "item-summary",
	}
	digest := ConversationDeletionDigest("workspace_W", "t1", base)
	mutations := map[string]func(*ConversationDeletionRequest){
		"deletion":      func(r *ConversationDeletionRequest) { r.DeletionID = "del-2" },
		"summary":       func(r *ConversationDeletionRequest) { r.SummarySHA256 = ContentSHA256("# other") },
		"target thread": func(r *ConversationDeletionRequest) { r.TargetThreadID = "t3" },
		"target item":   func(r *ConversationDeletionRequest) { r.TargetItemID = "item-other" },
	}
	for name, mutate := range mutations {
		changed := base
		mutate(&changed)
		if ConversationDeletionDigest("workspace_W", "t1", changed) == digest {
			t.Fatalf("changing %s did not change the digest", name)
		}
	}
	if ConversationDeletionDigest("workspace_W", "t3", base) == digest {
		t.Fatal("changing the source thread did not change the digest")
	}
}
