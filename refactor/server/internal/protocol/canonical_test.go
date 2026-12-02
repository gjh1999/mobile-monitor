package protocol

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"testing"
)

const opOneCanonical = `{"branch":"main","device_id":"device_A","operation":{"base_version":7,"path":"p","sha256":"0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263","size":39,"type":"file.updated"},"operation_id":"op-1","workspace_id":"workspace_W"}`

var expectedDigests = map[string]string{
	"op-1":           "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59",
	"op-2":           "763702295840575c0e9439db3ad9f20e6b99d0ef574d372b272c7eaee3f3ca07",
	"op-3":           "042de4e729a9bb67902de8c50390d61d1e8de07816263cbbb9b7a92229446907",
	"op-4":           "01437e936ebaa697fe66a2e17b0d5e446736489364cfdff9ecc45a12c147903d",
	"op-5":           "dd7fa64adca8541e816ef662d2c1590a11eb1aadfc6890e5603725f913c49abe",
	"op-6":           "d22e476e9d68ce050427267e81469a3b2c3f0d46f99ed1e194ba4e02571a75c2",
	"op-7":           "bc15731870d212b4a8bb5109501f1fd2158e15d8f176e573f51127c2ca33259f",
	"op-8":           "61913f7d65320e459726fcac771953cc33c7028b653e2edd1a522d74e5c3e77b",
	"op-1-alt-bytes": "ff533c3520a7dc2fb260e512b603ef115ed2d2eb31ec99d6c43123d0090002eb",
	"op-1-alt-base":  "494acda2dc18c0937bb82fccc710a691c82a87ce6f9634587369adcf12d11659",
}

type fixtureFile struct {
	Contents   map[string]fixtureContent   `json:"contents"`
	Operations map[string]fixtureOperation `json:"operations"`
}

type fixtureContent struct {
	Text   string `json:"text"`
	Size   int64  `json:"size"`
	SHA256 string `json:"sha256"`
}

type fixtureOperation struct {
	OperationID string `json:"operation_id"`
	DeviceID    string `json:"device_id"`
	Branch      string `json:"branch"`
	Type        string `json:"type"`
	Path        string `json:"path"`
	BaseVersion *int64 `json:"base_version"`
	ContentKey  string `json:"content_key"`
	SHA256      string `json:"sha256"`
	Size        *int64 `json:"size"`
	FromPath    string `json:"from_path"`
	FromBase    *int64 `json:"from_base_version"`
	Digest      string `json:"request_digest"`
}

func TestFixtureContentHashes(t *testing.T) {
	fixtures := loadFixtures(t)
	for key, content := range fixtures.Contents {
		sum := sha256.Sum256([]byte(content.Text))
		if got := hex.EncodeToString(sum[:]); got != content.SHA256 {
			t.Errorf("%s hash = %s, want %s", key, got, content.SHA256)
		}
		if int64(len(content.Text)) != content.Size {
			t.Errorf("%s size = %d, want %d", key, len(content.Text), content.Size)
		}
	}
}

func TestRequestDigestsAgainstFixture(t *testing.T) {
	fixtures := loadFixtures(t)
	for key, op := range fixtures.Operations {
		operation := Operation{
			Type:            op.Type,
			Path:            op.Path,
			BaseVersion:     op.BaseVersion,
			SHA256:          op.SHA256,
			Size:            op.Size,
			FromPath:        op.FromPath,
			FromBaseVersion: op.FromBase,
		}
		got := RequestDigest("workspace_W", op.DeviceID, op.Branch, op.OperationID, operation)
		if got != op.Digest {
			t.Errorf("%s digest = %s, want %s", key, got, op.Digest)
		}
		if want := expectedDigests[key]; want != "" && got != want {
			t.Errorf("%s digest = %s, hardcoded expectation %s", key, got, want)
		}
	}
}

func TestOpOneCanonicalString(t *testing.T) {
	op := Operation{
		Type:        TypeUpdated,
		Path:        "p",
		BaseVersion: int64Ptr(7),
		SHA256:      "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
		Size:        int64Ptr(39),
	}
	if got := CanonicalString("workspace_W", "device_A", "main", "op-1", op); got != opOneCanonical {
		t.Fatalf("canonical string mismatch:\n got %s\nwant %s", got, opOneCanonical)
	}
}

func TestDeletedDigestIgnoresSizeAndHash(t *testing.T) {
	withExtras := Operation{Type: TypeDeleted, Path: "p", BaseVersion: int64Ptr(7), SHA256: "ignored", Size: int64Ptr(999)}
	clean := Operation{Type: TypeDeleted, Path: "p", BaseVersion: int64Ptr(7)}
	if RequestDigest("workspace_W", "device_A", "main", "op-9", withExtras) != RequestDigest("workspace_W", "device_A", "main", "op-9", clean) {
		t.Fatal("delete digest must bind only type, path and base_version")
	}
}

func TestValidatePath(t *testing.T) {
	valid := []string{"p", "src/main.go", "目录/文件.txt", "a b/c-d_e"}
	for _, value := range valid {
		if err := ValidatePath(value); err != nil {
			t.Errorf("%q rejected: %v", value, err)
		}
	}
	invalid := []string{"", "/abs", "a/../b", "./a", "a//b", "a\\b", "C:name", "a/"}
	for _, value := range invalid {
		if err := ValidatePath(value); err == nil {
			t.Errorf("%q accepted", value)
		}
	}
}

func loadFixtures(t *testing.T) fixtureFile {
	t.Helper()
	body, err := os.ReadFile("../../../docs/protocol-draft/fixtures.json")
	if err != nil {
		t.Fatalf("read shared fixtures: %v", err)
	}
	var fixtures fixtureFile
	if err := json.Unmarshal(body, &fixtures); err != nil {
		t.Fatalf("decode shared fixtures: %v", err)
	}
	return fixtures
}

func int64Ptr(value int64) *int64 { return &value }
