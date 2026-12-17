export type OleErrorCode = 'not_ole' | 'unreadable' | 'not_found';

export class OleError extends Error {
  readonly code: OleErrorCode;

  constructor(code: OleErrorCode, message: string) {
    super(message);
    this.name = 'OleError';
    this.code = code;
  }
}
