# ssl_chain 测试夹具

openssl 生成的合成测试链，无真实证书与私钥（私钥即用即弃，不入库）。

## 证书

| 文件 | subject CN | 签发者 | 扩展 |
| --- | --- | --- | --- |
| `root.pem` | DevTools Test Root CA | 自签名 | CA:TRUE（无 pathlen） |
| `cross_g2.pem` | DevTools Test Root G2 | `root` 交叉签发 | CA:TRUE（无 pathlen）——交叉签名根形态 |
| `root_g2.pem` | DevTools Test Root G2 | 自签名 | CA:TRUE（无 pathlen）——与 `cross_g2` 同 subject DN |
| `inter.pem` | DevTools Test Intermediate CA | `root` | CA:TRUE pathlen:0 |
| `inter_g2.pem` | DevTools Test G2 TLS CA | `root_g2` | CA:TRUE pathlen:0 |
| `leaf.pem` | example.test | `inter` | CA:FALSE |
| `leaf_g2.pem` | g2.example.test | `inter_g2` | CA:FALSE |

交叉签名场景：`leaf_g2 → inter_g2 → { cross_g2 → root, root_g2 }`，即终端可经自签名
根与经交叉签名根两条路径到达锚点。单链构建只走一条链（优先经自签名根），
`cross_g2`/`root` 作为链外证书缀后。

## 重新生成

```sh
set -e; W=$(mktemp -d); cd "$W"
CA_EXT='basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign'
INTER_EXT='basicConstraints=critical,CA:TRUE,pathlen:0
keyUsage=critical,keyCertSign,cRLSign'
LEAF_EXT='basicConstraints=critical,CA:FALSE
keyUsage=digitalSignature,keyEncipherment'
req_ext() { printf 'prompt=no\n[req]\ndistinguished_name=dn\n[dn]\nCN=%s\nO=DevTools Test\n' "$1"; }

openssl req -x509 -newkey rsa:2048 -nodes -keyout root.key -out root.pem -days 3650 \
  -subj "/CN=DevTools Test Root CA/O=DevTools Test" -set_serial 0x$(openssl rand -hex 8) \
  -config <(req_ext "DevTools Test Root CA") \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign
openssl req -x509 -newkey rsa:2048 -nodes -keyout root_g2.key -out root_g2.pem -days 3650 \
  -subj "/CN=DevTools Test Root G2/O=DevTools Test" -set_serial 0x$(openssl rand -hex 8) \
  -config <(req_ext "DevTools Test Root G2") \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign

issue() { # $1 subj $2 csr前缀 $3 out $4 CAcert $5 CAkey $6 extfile
  openssl req -newkey rsa:2048 -nodes -keyout "$2.key" -out "$2.csr" -subj "$1"
  openssl x509 -req -in "$2.csr" -CA "$4" -CAkey "$5" -set_serial 0x$(openssl rand -hex 8) \
    -days 3650 -extfile "$6" -out "$3"
}
printf '%s\n' "$CA_EXT" > ca.cnf
printf '%s\n' "$INTER_EXT" > inter.cnf
printf '%s\n' "$LEAF_EXT" > leaf.cnf

issue "/CN=DevTools Test Root G2/O=DevTools Test"     cg2 cross_g2.pem root.pem root.key ca.cnf
issue "/CN=DevTools Test G2 TLS CA/O=DevTools Test"   ig2 inter_g2.pem root_g2.pem root_g2.key inter.cnf
issue "/CN=DevTools Test Intermediate CA/O=DevTools Test" it  inter.pem    root.pem  root.key  inter.cnf
issue "/CN=example.test/O=DevTools Test"              lf  leaf.pem      inter.pem    inter.key    leaf.cnf
issue "/CN=g2.example.test/O=DevTools Test"           lg2 leaf_g2.pem   inter_g2.pem ig2.key      leaf.cnf

# 验签：leaf_g2 → root_g2 应 OK；inter_g2 对 root 验签失败属预期（密钥不同）
openssl verify -CAfile root_g2.pem -untrusted inter_g2.pem leaf_g2.pem
cp *.pem /path/to/devtools/tests/fixtures/ssl_chain/
```

工具本身只做 DN 匹配（RFC 5280 issuer/subject 完整 DN 相等）构建链，不验证 CA 证书
签名，与证书查看器/SSL 检测的历史口径一致。
