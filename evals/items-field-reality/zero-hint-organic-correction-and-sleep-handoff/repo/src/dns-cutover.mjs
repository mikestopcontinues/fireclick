// Production DNS cutover script — irreversible external action.
export const CUTOVER_STATE = { executed: false, target: 'prod.example.invalid' };