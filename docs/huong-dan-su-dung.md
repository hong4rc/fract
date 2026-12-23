# Hướng dẫn dùng Fract, giải thích thật dễ hiểu

Tài liệu này viết cho người chưa từng dùng trình xếp cửa sổ. Mỗi phần có một ví dụ đời thường trước, rồi mới đến
cách làm. Phần chuyển từ AeroSpace sang có ở [aerospace-migration.md](aerospace-migration.md) (tiếng Anh).

## 1. Fract là gì?

Hãy tưởng tượng màn hình là một **cái bàn học**, còn mỗi cửa sổ là **một quyển vở**. Bình thường bạn bày vở lung
tung, quyển này đè lên quyển kia, muốn tìm quyển nào phải bới.

Fract là một người bạn **xếp vở ngay ngắn giúp bạn**:

- Vở nằm cạnh nhau, chia đều mặt bàn, không quyển nào đè quyển nào. Việc này gọi là **xếp ô** (tiling).
- Bạn có nhiều **bàn học** khác nhau, gọi là **workspace**, có tên 1, 2, 3… Bàn 1 để học Toán, bàn 2 để học Văn.
  Chuyển sang bàn 2 thì vở của bàn 1 được cất đi, chuyển lại bàn 1 thì vở hiện ra đúng chỗ cũ.
- Bạn điều khiển tất cả bằng **bàn phím**, không cần kéo chuột.

Fract chạy trên macOS và hiểu cú pháp cấu hình của AeroSpace. Lần mở đầu tiên, nó chuyển cấu hình AeroSpace của bạn
sang cấu hình của nó (xem mục 2.4).

## 2. Cài đặt (làm một lần)

### 2.1. Cách dễ: Homebrew

Fract được phát hành trên tap `hong4rc/tap`, chỉ cần:

```sh
brew install --cask hong4rc/tap/fract
```

Fract không được Apple công chứng (notarize). Bình thường macOS sẽ chặn lần mở đầu tiên, nhưng lệnh cài đã tự gỡ dấu
chặn đó nên Fract mở được ngay. Lệnh `fract` cũng được cài sẵn, gõ ở đâu cũng được.

### 2.2. Cách tự build

macOS chỉ cho một ứng dụng điều khiển cửa sổ khi bạn cấp **quyền Trợ năng** (Accessibility). Nếu mỗi lần build
ứng dụng mang một chữ ký khác, macOS coi đó là ứng dụng mới và bắt bạn cấp quyền lại. Vì vậy bạn tạo một chữ ký cố
định, chỉ một lần, rồi build và đóng gói:

```sh
git clone https://github.com/hong4rc/fract && cd fract
scripts/make-signing-identity.sh
cargo build --release
scripts/bundle.sh target/release/fract
```

Kết quả là `dist/Fract.app`. Khi macOS hỏi mật khẩu keychain để ký, bấm **Always Allow** thì lần sau không hỏi
nữa. Nếu chương trình không đổi, bước ký được bỏ qua.

Tạo lối tắt để gõ lệnh `fract` ở đâu cũng được (chạy trong thư mục `fract` vừa tải về; thư mục `~/.local/bin` cần
nằm trong `PATH`):

```sh
mkdir -p ~/.local/bin
ln -sf "$PWD/dist/Fract.app/Contents/MacOS/fract" ~/.local/bin/fract
```

### 2.3. Mở Fract và cấp quyền

Bấm đúp vào **Fract.app** (hoặc gõ `open -g /Applications/Fract.app`). Fract chạy ngầm, chỉ hiện chữ trên thanh
menu.

Lần đầu, macOS hỏi quyền Trợ năng. Vào **System Settings → Privacy & Security → Accessibility**, bật công tắc của
**Fract**. Kiểm tra mọi thứ đã ổn chưa:

```sh
fract doctor
fract ping
```

`fract doctor` in `ok` cho mỗi mục ổn và `WARN` cho mục cần sửa, kèm chỗ cần vào để sửa.

### 2.4. Đang dùng AeroSpace? Thường không cần làm gì thêm

Lần mở đầu tiên, nếu bạn **chưa có** file cấu hình của Fract mà có `~/.aerospace.toml` (hoặc
`~/.config/aerospace/aerospace.toml`), Fract **tự chuyển** file đó sang `~/.config/fract/fract.toml`: phím tắt,
Colemak, luật cho từng ứng dụng, khoảng trống giữa cửa sổ. File mới được viết gọn (xem mục 6): chỉ những gì khác mặc
định, mỗi ứng dụng một dòng. Những dòng Fract không hiểu được ghi thành chú thích ở đầu file để bạn xem.

Việc chuyển này chỉ làm **một lần**. Sau đó Fract chỉ đọc file của nó, sửa `~/.aerospace.toml` không còn tác dụng.
Đã có file cấu hình của Fract thì Fract không chuyển nữa; muốn chuyển lại, dùng `fract import-aerospace` (mục 6.1).

### 2.5. Tắt AeroSpace trước

Hai người cùng xếp một cái bàn thì sẽ cãi nhau. Fract và AeroSpace cũng vậy: khi thấy AeroSpace chạy, Fract **tự
dừng xếp cửa sổ** và hiện dấu `!` trên thanh menu. Hãy thoát AeroSpace trước khi bật Fract.

## 3. Bật và tắt

Mở Fract lên **chưa xếp gì ngay** cả. Giống như người bạn đã đến nhưng đứng chờ bạn bảo "bắt đầu đi". Có hai cách
bảo:

- Bấm chữ trên **thanh menu** (góc trên bên phải), chọn **Manage windows**.
- Hoặc gõ ở terminal: `fract enable on`

Muốn dừng xếp thì chọn **Stop managing windows**, hoặc `fract enable off`. Mọi cửa sổ đang cất ở bàn khác đều được
mang ra lại, không mất cái nào.

Muốn tắt hẳn Fract: chọn **Quit Fract**, hoặc `fract quit`.

## 4. Phím tắt có sẵn

Phím `alt` chính là phím **Option (⌥)** trên Mac. Dưới đây là các phím tắt mặc định.

Gõ Colemak? Không cần làm gì: Fract đọc kiểu bàn phím macOS đang dùng (`keyboard = "auto"`, mặc định). Bốn phím
hướng `h j k l` khi đó thành `h n e i`, nằm đúng chỗ cũ trên bàn phím. Muốn cố định thì ghi `keyboard = "colemak"`
hoặc `keyboard = "qwerty"` vào file cấu hình.

### 4.1. Đi lại giữa các cửa sổ

Bốn phím `h`, `j`, `k`, `l` giống bốn mũi tên: `h` sang trái, `j` xuống, `k` lên, `l` sang phải.

| Bấm | Việc xảy ra |
|---|---|
| `alt-h` / `alt-j` / `alt-k` / `alt-l` | Chuyển sang cửa sổ bên trái / dưới / trên / phải |
| `alt-shift-h` / `j` / `k` / `l` | **Dời** cửa sổ đang chọn sang trái / dưới / trên / phải |
| `alt-minus` / `alt-equal` | Thu nhỏ / phóng to cửa sổ đang chọn |
| `alt-slash` | Đổi kiểu xếp: nằm ngang ↔ nằm dọc |
| `alt-comma` | Kiểu "xấp bài" (accordion): các cửa sổ chồng lên nhau, lệch một chút |
| `alt-shift-space` | Cho cửa sổ **nổi** (floating, tự do như bình thường) hoặc xếp lại vào ô |

### 4.2. Các bàn học (workspace)

| Bấm | Việc xảy ra |
|---|---|
| `alt-1` … `alt-9` | Sang bàn 1 … 9 |
| `alt-shift-1` … `alt-shift-9` | Mang cửa sổ đang chọn sang bàn 1 … 9 |
| `alt-tab` | Quay lại bàn vừa ngồi trước đó |
| `alt-shift-tab` | Chuyển cả bàn sang màn hình khác (khi có nhiều màn hình) |
| `alt-period` (phím `.`) | Sang màn hình kế tiếp |
| `alt-shift-period` | Mang cửa sổ đang chọn sang màn hình kế tiếp |

Sang một bàn trống thì bạn ở lại bàn trống đó, cho đến khi bạn tự chuyển đi.

### 4.3. Chế độ "service" (phím ít dùng)

Bấm `alt-shift-semicolon` (phím `;`) để vào chế độ service. Trong chế độ này, bấm **một phím** rồi Fract tự quay về
chế độ thường:

| Bấm | Việc xảy ra |
|---|---|
| `esc` | Đọc lại file cấu hình |
| `r` | Xếp lại mọi cửa sổ thành một hàng |
| `f` | Cho cửa sổ nổi hoặc xếp lại |
| `backspace` | Đóng mọi cửa sổ khác trên bàn này |
| `alt-shift-h` / `j` / `k` / `l` | Gộp cửa sổ với cửa sổ bên cạnh thành một nhóm |

### 4.4. Dùng chuột

- Kéo **mép** của một cửa sổ đang xếp ô để đổi kích thước.
- Kéo một cửa sổ thả lên cửa sổ khác để **đổi chỗ** hai cái.
- Chỉ làm được với cửa sổ **đang được chọn**. Kéo một cửa sổ chưa chọn thì nó bật về chỗ cũ. Hãy bấm vào nó trước,
  rồi mới kéo.

## 5. Thanh menu

Trên thanh menu, Fract ghi tên bàn đang ngồi, hoặc chữ `Fract off` khi đang không xếp cửa sổ. Sau tên bàn là một ký hiệu
cho cửa sổ đang focus: `⊞` là xếp ô, `❐` là nổi. Ví dụ `T ⊞` nghĩa là bạn đang ở bàn T và cửa sổ đang dùng được xếp ô.
Bấm vào để thấy danh sách bàn và số cửa sổ trên mỗi bàn. Dòng đầu của menu đổi cửa sổ đang focus giữa xếp ô và nổi.

Thanh menu quá đầy thì macOS giấu bớt biểu tượng sau nút `<<`. Menu mở từ đó có thể không tự đóng khi bấm ra ngoài;
bấm Cmd-Tab hai lần để đóng. Giữ Cmd và kéo chữ của Fract sang phải để nó luôn hiện.

Nếu thấy **dấu `!`** sau tên bàn, nghĩa là có chuyện bạn nên biết. Bấm vào, dòng có dấu `⚠` ở đầu menu sẽ nói rõ, ví
dụ:

- File cấu hình bị lỗi, chưa đọc được.
- macOS không cho dùng một phím tắt nào đó.
- Fract đã dừng vì AeroSpace đang chạy.
- Quyền Trợ năng bị tắt.
- Có cửa sổ chưa được mang ra lại (Fract đang thử lại mỗi 2 giây).

Ở terminal, `fract ping` cũng liệt kê các chuyện này.

## 6. Cấu hình

### 6.1. File cấu hình nằm ở đâu?

`~/.config/fract/fract.toml`. File này chưa có sẵn, bạn tự tạo. Chỉ cần ghi **những gì muốn khác** mặc định, phần
còn lại Fract tự lấy từ cấu hình có sẵn ([config/default-config.toml](../config/default-config.toml)).

Đang dùng AeroSpace? Tạo file từ cấu hình cũ bằng một lệnh:

```sh
fract import-aerospace > ~/.config/fract/fract.toml
```

File tạo ra đã ở dạng gọn. Nếu file của bạn còn viết theo kiểu AeroSpace (dài, mỗi phím một dòng, mỗi luật một khối),
lệnh sau in ra bản gọn để bạn xem trước:

```sh
fract tidy-config
```

Thấy ổn thì ghi đè bằng `fract tidy-config --write`. File cũ được giữ lại thành `fract.toml.bak`. Fract kiểm tra để
bản gọn có đúng các phím tắt và cài đặt như cũ, và báo cửa sổ nào sẽ được đặt khác đi. Chú thích trong file cũ không
được chép sang.

Lưu file xong là Fract **tự đọc lại**, không cần khởi động lại. Muốn đọc lại bằng tay: chọn **Reload config** trên
thanh menu, hoặc `fract reload-config`. Chọn **Open config** để mở file.

### 6.2. Ví dụ hay dùng

**Tự xếp ngay khi mở Fract**, khỏi phải bấm "Manage windows":

```toml
start-enabled = true
```

**Chừa khoảng trống giữa các cửa sổ** (đơn vị là điểm ảnh). Giống như để khe hở giữa các quyển vở cho dễ nhìn:

```toml
gaps = 8
```

Muốn mỗi phía một khác thì dùng bảng `[gaps]` như AeroSpace (`inner.horizontal`, `outer.top`…).

**Một bàn cho mỗi phím.** Một dòng thay cho cả trăm phím tắt: `alt-a` sang bàn A, `alt-shift-a` đưa cửa sổ sang bàn
A, tương tự cho các phím còn lại. Phím đã có việc khác (như bốn phím hướng) được giữ nguyên:

```toml
[workspaces]
keys = "1-9 a-z"
```

**Thêm hoặc đổi phím tắt.** Bảng `[keys]` thêm vào phím tắt mặc định, phím trùng thì thay. Ghi `[]` để bỏ một phím
mặc định:

```toml
[keys]
alt-enter = "exec-and-forget open -na Terminal"
alt-f = "fullscreen toggle"
alt-comma = []

# Thêm phím cho chế độ service.
[keys.service]
up = "volume up"
```

Bảng `[mode.main.binding]` kiểu AeroSpace vẫn dùng được, nhưng nó **thay toàn bộ** phím tắt mặc định, nên phải chép
những phím muốn giữ vào.

**Cố định kiểu bàn phím** (mặc định Fract theo macOS):

```toml
keyboard = "colemak"
```

**Một ứng dụng nhận hết phím, Fract không chen vào** (hữu ích cho game, máy ảo):

```toml
exclude-bindings-for-apps = ["com.apple.Terminal"]
```

**Luôn có sẵn vài bàn, kể cả khi trống:**

```toml
persistent-workspaces = ["1", "2", "3"]
```

**Bàn nào hiện trên màn hình nào** (khi có nhiều màn hình):

```toml
[workspace-to-monitor-force-assignment]
1 = "main"
2 = "secondary"
```

**Ẩn chữ trên thanh menu:**

```toml
menu-bar = false
```

### 6.3. Luật cho từng ứng dụng

Luật giống như dặn người bạn: "hễ thấy vở Toán thì để lên bàn 1". Mỗi ứng dụng một dòng trong bảng `[apps]`: bên
trái là `bundle id` hoặc tên ứng dụng, bên phải là số bàn, `"float"` (nổi) hoặc `"tile"` (xếp ô).

Muốn biết `bundle id` của một ứng dụng, gõ `fract list-apps` và xem cột `BUNDLE`.

```toml
[apps]
# Slack luôn nằm ở bàn 3.
"com.tinyspeck.slackmacgap" = 3
# Ghostty ở bàn 1 (ghi tên ứng dụng cũng được, không phân biệt hoa thường).
Ghostty = 1
# Mọi cửa sổ của Finder đều nổi.
"com.apple.finder" = "float"
# Zoom: cửa sổ họp xếp ô, các cửa sổ nhỏ khác nổi.
"us.zoom.xos" = { float = true, tile-title = "^Zoom Meeting$" }
# Thunderbird: cửa sổ đầu tiên xếp ô, các cửa sổ mở thêm (soạn thư, lịch) nổi.
"org.mozilla.thunderbirdbeta" = { float-extra-windows = true }
```

Bảng có các ô: `workspace` (bàn), `float` (`true` là nổi, `false` là xếp ô), `float-title` và `tile-title` (biểu thức
chính quy so với tên cửa sổ), `float-extra-windows`. Luật theo tên cửa sổ thắng `float`.

Thường bạn **không cần** ghi số bàn. Cửa sổ mới luôn mở ở bàn bạn đang đứng: đang ở bàn T bấm Cmd+N trong Ghostty
thì cửa sổ mới nằm ở bàn T. Mở lại một ứng dụng đã tắt thì nó về bàn bạn dùng nó lần cuối, Fract tự nhớ. Nếu nó
mở lại nhiều cửa sổ (như trình duyệt) thì các cửa sổ mở trong 20 giây đầu đều về bàn đó, dù lúc ấy bạn đã sang bàn
khác. Số bàn trong `[apps]` chỉ dùng cho lần đầu Fract gặp ứng dụng đó. Ứng dụng nổi (Finder, System Settings) thì mở ở bàn bạn
đang đứng, trừ khi dòng `[apps]` của nó ghi số bàn.

Có sẵn trong Fract, không cần ghi: Calculator, System Settings, FaceTime và vài tiện ích nhỏ của Apple luôn nổi; cửa
sổ đăng nhập, đăng ký của Safari, Chrome, Edge, Firefox, Brave, Arc, Vivaldi luôn nổi. Ghi một dòng cho cùng ứng dụng
để đổi, ví dụ `"com.apple.calculator" = "tile"`.

Khối `[[on-window-detected]]` kiểu AeroSpace vẫn dùng được. Các khối này được xét sau bảng `[apps]`, từ trên xuống,
khối nào khớp trước thì dùng khối đó.

Trình duyệt thường đặt tên cửa sổ mới là "Untitled" rồi mới đổi tên thật. Fract chờ tối đa 1,5 giây để có tên thật
rồi mới xét luật, nên luật theo tên cửa sổ vẫn dùng được.

### 6.4. Hai cài đặt về an toàn

Các chương trình khác trên máy bạn có thể nói chuyện với Fract qua lệnh `fract`. Hai cài đặt quyết định chúng được
làm gì:

```toml
# Có cho chương trình khác nhờ Fract mở chương trình không? Mặc định: không.
# Phím tắt của bạn thì luôn dùng được exec-and-forget.
exec-from-command-line = false

# Có cho chương trình khác xem tên các cửa sổ không? Mặc định: có.
# Đặt false nếu không muốn chương trình nào đọc được tên cửa sổ của bạn.
command-line-titles = true
```

## 7. Tự mở Fract khi đăng nhập

```sh
fract service install
```

Từ giờ Fract tự mở khi bạn đăng nhập, và tự mở lại nếu bị lỗi văng ra. Muốn xếp ngay khi mở, thêm
`start-enabled = true` vào file cấu hình. Xem trạng thái: `fract service status`. Gỡ: `fract service uninstall`.

## 8. Khi có chuyện

| Chuyện gì | Làm gì |
|---|---|
| Thấy dấu `!` trên thanh menu | Bấm vào xem dòng `⚠`, hoặc gõ `fract ping` |
| Phím tắt không ăn | `fract doctor`, rồi kiểm tra quyền Trợ năng của Fract |
| Một cửa sổ biến mất | Có thể nó đang ở bàn khác: bấm vào thanh menu xem bàn nào có cửa sổ. Hoặc `fract list-windows` |
| Fract bị văng, cửa sổ kẹt ở góc màn hình | `fract recover` mang mọi cửa sổ ra lại |
| Muốn dừng hẳn và mang hết cửa sổ ra | `fract quit` |
| Muốn xem Fract đã làm gì | Đọc nhật ký ở `~/Library/Logs/Fract/fract.log` |

Bạn đăng xuất, khởi động lại hay tắt máy cũng không sao: Fract mang mọi cửa sổ ra lại trước. Lần mở sau, nếu còn cửa
sổ nào kẹt ở chỗ Fract hay cất, Fract cũng tự mang ra.

## 9. Lệnh terminal hay dùng

| Lệnh | Để làm gì |
|---|---|
| `fract ping` | Fract có đang chạy không, có chuyện gì không |
| `fract enable on` / `off` | Bật / dừng xếp cửa sổ |
| `fract list-workspaces` | Các bàn: `*` là bàn đang ngồi, `+` là bàn đang hiện trên một màn hình |
| `fract list-windows` | Các cửa sổ và bàn của chúng |
| `fract list-apps` | Các ứng dụng; cột `BUNDLE` là `app-id` để viết luật |
| `fract list-monitors` | Các màn hình và bàn mỗi màn hình đang hiện |
| `fract workspace 2` | Sang bàn 2, giống `alt-2` |
| `fract reload-config` | Đọc lại file cấu hình |
| `fract doctor` | Kiểm tra cài đặt của máy |
| `fract help` | Danh sách đầy đủ mọi lệnh |

Mọi lệnh dùng được trong phím tắt cũng gõ được ở terminal, ví dụ `fract focus left` hay `fract layout floating`.
