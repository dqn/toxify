# maomao

[English](https://github.com/dqn/maomao/blob/main/README.md) | 日本語

プロジェクト全体、または変更した行だけを対象にするミューテーションテストツールです。

`maomao` はコードを 1 行ずつ取り除いてテストを走らせ、それでもテストが通ってしまう行を一覧にします。JavaScript と TypeScript では、条件、引数、`await` など、行の一部だけを変えることも試します。どのテストも気付かない変更があれば、そこにテストが足りていません。

- **比較した 4 ツールで最速**: [測定した](#速度) 5 つのライブラリすべてで、`@dqn/maomao` は `@stryker-mutator/core`、`@mizchi/mutator`、`mootant` より短い時間で終わりました。テストを一度読み込んだら、変更を次々に切り替えて試します。各テストが試すのは、そのテストが通るコードの変更だけです。ほとんどの変更では Vitest を起動し直しません。
- **メモリをあまり使わない**: たいていは、コードのコピー 1 つと、ヒープの小さい Vitest 1 つで足ります。

```sh
npm install --save-dev @dqn/maomao
```

macOS と Linux で動き、Git と Node が必要です。走らせるテストは Vitest で探しますが、他のコマンドも指定できます。`npx` で実行するときは `npx @dqn/maomao` としてください。npm の `maomao` は別のパッケージです。

## 速度

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/dqn/maomao/main/docs/speed-dark.svg">
  <img src="https://raw.githubusercontent.com/dqn/maomao/main/docs/speed-light.svg" width="720" alt="下の表の秒数の棒グラフ。5 つのライブラリすべてで @dqn/maomao が最も短い。">
</picture>

ライブラリの `src` 全体を、キャッシュなしで試したときの秒数です。括弧内は、試した変更の数です。

|  | `@dqn/maomao` | [`@stryker-mutator/core`](https://stryker-mutator.io) | [`@mizchi/mutator`](https://github.com/mizchi/mutator) | [`mootant`](https://github.com/mootantjs/mootant) |
| --- | --- | --- | --- | --- |
| [defu](https://github.com/unjs/defu) | **0.9 秒** (108) | 2.7 秒 (103) | 2.8 秒 (107) | 3.6 秒 (59) |
| [scule](https://github.com/unjs/scule) | **2.2 秒** (193) | 2.8 秒 (81) | 5.3 秒 (154) | 7.9 秒 (126) |
| [cookie-es](https://github.com/unjs/cookie-es) | **3.6 秒** (751) | 9.4 秒 (725) | 11.4 秒 (730) | 16.9 秒 (509) |
| [ufo](https://github.com/unjs/ufo) | **11.0 秒** (1,336) | 15.4 秒 (1,017) | 26.8 秒 (1,136) | 29.5 秒 (864) |
| [pathe](https://github.com/unjs/pathe) | **56.5 秒** (1,312) | 62.9 秒 (957) | 63.7 秒 (1,026) | 290 秒で打ち切り |

どれも標準の設定で 1 つずつ 3 回走らせた中央値です。コマンドは `maomao run`、`src/**/*.ts` を対象に `@stryker-mutator/vitest-runner` を使う `stryker run`、`mutator`、`mootant run src --no-cache` です。`mootant` の pathe だけは、1 回走らせて打ち切りました。2027 年 1 月に、`@dqn/maomao` 0.2.1、`@stryker-mutator/core` 10.3.0、`@mizchi/mutator` 0.5.15、`mootant` 0.7.0、Vitest 5.1.2、Node 26 を使い、12 コアの Apple M3 Pro で測りました。ツールごとに試す変更が違うので、比べているのは全体の実行時間で、変更 1 つあたりの時間ではありません。プロジェクトによって結果は変わります。

## 使い方

テストのあるパッケージで実行します。

```sh
maomao run                         # カレントディレクトリのソースファイルすべて
maomao run src/add.ts lib          # 指定したファイルとディレクトリ
maomao run src/add.ts:2,10-20      # 指定した行
maomao run --since main            # main から変更したところ（コミット前のものも含む）
maomao run --commit <commit>       # 1 つのコミット、または <base>..<head> の範囲
maomao run src -- go test ./...    # 任意のコマンドで、任意の言語に
```

```text
 ✗ src/add.ts:2 if (strict && a > 1e15) {
     with `strict && a > 1e15` replaced by `a > 1e15` [21dd7dcc]
     with `>` replaced by `>=` [9dd0d463]
     with `1e15` replaced by `1000000000000001` [519cfad2]
 ✗ src/add.ts:5 if (b > 1e15 && strict) console.log("large"); [dad11d29]
 ✗ src/add.ts:6 return Math.max(a + b, -1e15);
     with `1e15` replaced by `1000000000000001` [f4e4157e]

3 line(s) tried: 2 needed, 1 not needed for the command to pass
12 change(s) inside a line: 8 noticed, 4 not noticed
```

この例では、`strict` をオフにして `add` を呼ぶテストがなく、5 行目は何も確かめられておらず、どちらの上限値のテストもありません。ただし、結果のすべてがテスト不足とは限りません。動作が変わらない変更では、テストは必ず通ります。

テストを直したら、関係するところだけを試し直せます。

```sh
maomao list src/add.ts                   # 何も実行せずに、試す内容と ID を表示
maomao run src/add.ts --only 9dd0d463    # その 1 つだけを試し、失敗したテストも表示

# テストだけを変えたあとで、気付かなくなった変更を探す
maomao run src/add.ts --json > before.json
maomao run src/add.ts --again before.json

# 自分で決めた変更を、任意の言語で
maomao run ci.yml:3 --sub 'retries: \d' --to 'retries: 0' -- node check.mjs
```

実行には数分かかることがあります。`--budget <seconds>` で時間を制限でき、関係するテストだけを走らせるコマンドを渡すと速くなります。`--shard 1/3` は 3 つに分けたうちの 1 つだけを試すので、複数のマシンで分担できます。同じポートを使うなど、テストを同時に走らせられないときや、メモリを節約したいときは `--concurrency 1` を使います。他のオプションは `maomao run --help` にあります。

## 追加したテストを確かめる

修正と一緒に書いたテストは、間違った理由で通っていることがあります。修正したコードを通っていなかったり、もともと正しかったことを確かめていたりする場合です。`maomao tests` はそれを手早く調べます。追加したテストを、変更ありの状態と、変更したソースファイルをすべて元に戻した状態の両方で走らせ、どちらでも通るものを一覧にします。Vitest が必要で、コミット済みの内容だけを判定します。

```sh
maomao tests                      # デフォルトブランチとの merge base から HEAD までに追加したもの
maomao tests --since develop      # 別のブランチとの merge base から
maomao tests --commit <commit> -- --project unit   # 1 つのコミットか範囲。-- の後は Vitest の引数
```

```text
 ✓ src/add.test.ts:6 clamps
     AssertionError: expected -1 to be +0 // Object.is equality
 ✗ src/add.test.ts:9 adds zero
     passes without the change

2 added: 1 fail without the change, 1 pass
```

| 記号 | JSON の `verdict` | 意味 |
| --- | --- | --- |
| ✓ | `proved` | 変更がなければ失敗する |
| ✗ | `unproved` | 変更がなくても通る |
| ~ | `type-only` | 変更がなくても通るが、型エラーになる |
| ? | `inconclusive` | 判定できない。変更がないと実行できないか、失敗したりしなかったりする |
| ! | `broken` | 変更があっても失敗する |
| - | `skipped` | 変更がある状態でスキップされる |

`✗` は確認が必要という印で、必ずしも問題ではありません。変更しても保ちたい動作を固定するテストもあります。どちらなのかは書いた人にしか分からないので、`✗` が出ないことを必須の条件にはしないでください。

変更で編集したテストも判定し、`(edited)` と表示します。そのテストが変更なしで通っても、終了コードは変わりません。`e2e` ディレクトリに追加したテストは、実際のサービスを操作するかもしれないので、`--e2e` を付けたときだけ走らせます。他のオプションは `maomao tests --help` にあります。

## ソースとして扱うもの

次のものを除くすべてのファイルです。テスト、テストの補助ファイルとフィクスチャ、Markdown、ドットファイル、`package.json`、`tsconfig` のファイル、JavaScript と TypeScript の `*.config.*`、ロックファイル。`--source <path>` と `--exclude <path>` で変えられます。パスはカレントディレクトリから、なければリポジトリのルートから探します。名前を指定したファイルは必ず試します。

差分を指定せず、コマンドも渡さないときは、JavaScript と TypeScript のファイルだけが対象になり、型だけの行は除かれます。

## 実行する場所

`maomao` は一時的なコピーの中でテストを走らせ、チェックアウトを書き換えません。ただし、コピーからはインストール済みのパッケージと、Git が無視していて大きすぎるファイルやディレクトリにリンクを張ります。そこに書き込むテストは、チェックアウト側のものに書き込むことがあります。

同じテストが同時に何度も走ることがあります。固定のポートを使うなど、それが原因で失敗するテストは、`maomao` が単独で走らせます。

次の実行のために残すものは、macOS では `~/Library/Caches/maomao`、Linux では `~/.cache/maomao` に置きます。`MAOMAO_CACHE=<dir>` を指定すると `<dir>/maomao` になります。消しても問題ありません。

## フックと CI

`maomao tests` は pre-push フックで使えるくらい速く終わります。ただし、変更しても保ちたい動作を固定するテストでも push は止まります。そうしたテストが多いなら、`--log <file>` を付けてバックグラウンドで走らせ、結果を `maomao tests report <file>` でまとめてください。

GitHub Actions では、どちらのコマンドも `--github` を付けると、`✗` の行に通知を表示します。`✗` があってもステップは成功させ、`maomao` が判定できなかったときだけ失敗させます。

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0 # merge base をたどるため
# Node を用意し、パッケージをインストールする
- run: npx @dqn/maomao tests --github || [ $? -eq 1 ]
```

## 制限

- `maomao tests` は、編集したテストを全体として判定します。変更がなければ失敗するアサーションが同じテストにあると、何も確かめていないアサーションを足しても気付きません。
- ソースではなくビルド結果を読むテストは、ビルドし直さないので、変更がなくても通ります。
- `*.test-d.ts` は走らせません。
- コピーの中ではサブモジュールが空のディレクトリになるので、そのファイルを読むテストは失敗します。
- インストール済みのパッケージは、コミットのロックファイルの内容によらず、チェックアウトのものを使います。
- Vitest 以外のコマンドが書き込んだものは元に戻しません。テストの後始末はコマンド側で行ってください。

## 開発

`cargo test` は単体テストを、`pnpm test` はそれに加えて `test` のテストを走らせます。`test` のテストは、小さなリポジトリに対して実際にプログラムを動かします。別の Vitest で走らせるには、`package.json` のパッケージをそのバージョンで別の場所にインストールし、その `node_modules` を `MAOMAO_TEST_MODULES` に指定します。

README のグラフは、`docs/speed.mjs` の数値を変えて `node docs/speed.mjs` を実行すると作り直せます。

`Cargo.toml` のバージョンと同じ `v0.1.0` のようなタグを push すると、npm パッケージが公開されます。

## ライセンス

MIT
