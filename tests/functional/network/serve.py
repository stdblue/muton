"""通信の失敗を作り分ける HTTP サーバー（tests/run.sh が 1 回の実行ごとに起動する）。

空いているポートで待ち受け、そのポート番号を標準出力に 1 行で出す。
  /ok            200
  /500           500（相手が失敗を返した）
  /hang          要求を受け取り、応答しない（呼び出し側が切るまで待つ）
  /close         要求を受け取り、応答せずに切断する
  /trunc         応答の本文の途中で切断する
  /garbage       HTTP ではない応答
  /flaky         1・2 回目は切断し、3 回目に 200
  /headers       受け取った X- で始まるヘッダーと Content-Type を返す
  /hits/<名前>   /<名前> が要求を受け取った回数
  /dead-port     接続を必ず拒否するポート番号
"""
import collections
import socket
import threading

hits = collections.Counter()
lock = threading.Lock()

# 待ち受けを始めないまま確保しておくので、他のプロセスに使われず、接続は必ず拒否される
dead = socket.socket()
dead.bind(("127.0.0.1", 0))


def reply(conn, body, status="200 OK"):
    data = str(body).encode()
    conn.sendall(f"HTTP/1.1 {status}\r\nContent-Length: {len(data)}\r\n\r\n".encode() + data)


def handle(conn):
    with conn:
        try:
            conn.settimeout(30)
            request = b""
            while b"\r\n\r\n" not in request:
                chunk = conn.recv(4096)
                if not chunk:
                    return
                request += chunk
            head, _, body = request.partition(b"\r\n\r\n")
            length = 0
            for line in head.split(b"\r\n")[1:]:
                name, _, value = line.partition(b":")
                if name.strip().lower() == b"content-length":
                    length = int(value)
            while len(body) < length:
                chunk = conn.recv(4096)
                if not chunk:
                    return
                body += chunk

            path = head.split(b" ")[1].decode()
            if path.startswith("/hits/"):
                with lock:
                    count = hits[path[len("/hits/"):]]
                return reply(conn, count)
            if path == "/dead-port":
                return reply(conn, dead.getsockname()[1])
            with lock:
                hits[path[1:]] += 1
                count = hits[path[1:]]

            if path == "/ok" or (path == "/flaky" and count >= 3):
                reply(conn, "ok")
            elif path == "/headers":
                lines = [l.decode() for l in head.split(b"\r\n")[1:]]
                reply(conn, "|".join(sorted(l for l in lines if l.lower().startswith(("x-", "content-type")))))
            elif path == "/500":
                reply(conn, "fail", "500 Internal Server Error")
            elif path == "/hang":
                conn.recv(1)
            elif path == "/trunc":
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart")
            elif path == "/garbage":
                conn.sendall(b"garbage\r\n\r\n")
        except OSError:
            pass


server = socket.socket()
server.bind(("127.0.0.1", 0))
server.listen(50)
print(server.getsockname()[1], flush=True)
while True:
    client, _ = server.accept()
    threading.Thread(target=handle, args=(client,), daemon=True).start()
