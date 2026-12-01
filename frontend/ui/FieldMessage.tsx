/** The message under a field an error named, until the field is edited. */
export function FieldMessage({ text }: { text: string | undefined }) {
  return text ? <small className="error">{text}</small> : null
}
