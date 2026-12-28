import { createServer } from "node:net"

/** Use PORT when the caller pinned one; otherwise reserve a free loopback port. */
export async function resolvePort(): Promise<number> {
  const pinned = process.env.PORT
  if (pinned) {
    return Number(pinned)
  }
  return await new Promise<number>((resolve, reject) => {
    const probe = createServer()
    probe.once("error", reject)
    probe.listen(0, "127.0.0.1", () => {
      const address = probe.address()
      const port = typeof address === "object" && address ? address.port : 0
      probe.close((error) => (error ? reject(error) : resolve(port)))
    })
  })
}
