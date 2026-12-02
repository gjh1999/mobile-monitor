import type {
  AckResult,
  LeaseRecord,
  ManifestResponse,
  OperationReceipt,
  OperationRequest,
  PullEventsResult,
  UploadObjectResult,
} from './protocol.js'

/**
 * 双端验收与桌面客户端共用的传输接口。
 *
 * 固定样例使用内存夹具实现；真实联调时换成 HttpTransport，
 * 由 A1/B1 的端点提供相同语义。
 */
export interface SyncTransport {
  uploadObject(
    workspaceId: string,
    sha256: string,
    bytes: Uint8Array,
  ): Promise<UploadObjectResult>

  downloadObject(workspaceId: string, sha256: string): Promise<Uint8Array>

  submitOperation(
    workspaceId: string,
    request: OperationRequest,
  ): Promise<OperationReceipt>

  pullEvents(
    workspaceId: string,
    stream: string,
    afterSeq: number,
  ): Promise<PullEventsResult>

  ack(workspaceId: string, stream: string, seq: number): Promise<AckResult>

  getManifest(workspaceId: string, snapshotId?: string): Promise<ManifestResponse>

  getOperation?(workspaceId: string, operationId: string): Promise<OperationReceipt>

  acquireLease?(
    workspaceId: string,
    deviceId: string,
    now: number,
  ): Promise<LeaseRecord>

  renewLease?(workspaceId: string, lease: LeaseRecord, now: number): Promise<LeaseRecord>

  releaseLease?(workspaceId: string, lease: LeaseRecord): Promise<void>
}
