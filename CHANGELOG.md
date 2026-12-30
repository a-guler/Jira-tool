# What's new

The app shows this list under "What's new". Each version has its changes in English, then in Turkish.

## 1.12.2
- Fixed: a test run now lists every NCR and bug that is linked to it. Those that are also linked to one of its tests were left out; the test is named beside them.
- Fixed: NCRs and bugs are found whichever way they are linked ("created" or "is created by"), also where a link rule says that other links do not count. This applies to test runs, their tests and the state of a story.

### Türkçe
- Düzeltildi: test koşumu artık kendisine bağlı tüm NCR ve hataları listeler. Testlerinden birine de bağlı olanlar listede yer almıyordu; şimdi ilgili test yanlarında yazar.
- Düzeltildi: NCR ve hatalar, hangi yönde bağlanmış olurlarsa olsunlar bulunur ("oluşturdu" veya "tarafından oluşturuldu"), bir bağlantı kuralı diğer bağlantıların sayılmadığını söylese bile. Bu, test koşumları, testleri ve hikâyenin durumu için geçerlidir.

## 1.12.1
- Assignee of a new NCR or bug: you choose it in the form before it is created. You, the assignees of the test run, story and test, and your team are listed; "Another person…" searches Jira. "Nobody" leaves it unassigned, also where Jira assigns new issues by itself.

### Türkçe
- Yeni NCR veya hatada atanan kişi: kayıt oluşturulmadan önce formda siz seçersiniz. Siz, test koşumunun, hikâyenin ve testin atananları ve ekibiniz listelenir; "Başka bir kişi…" Jira'da arar. "Kimse", Jira yeni kayıtları kendiliğinden atasa bile kaydı atanmamış bırakır.

## 1.12.0
- NCR on a passed test: report an issue you noticed although the test passed, from the list of a test run, while running a test, and in the small window. A minor severity is suggested, the description says that the test passed, and its result stays Passed.
- Passed with an NCR: such a test shows "NCR open" beside Passed, and so does its story. Test runs have a filter for them. They do not count as failed.
- NCR verification: "need attention" counts NCRs whose problem came back or whose corrective action is weak. NCRs that only have no verification test are counted separately. Longer descriptions are sent as a whole.
- AI server: if it refuses the thinking level, the app also tries another common form of it. If a long answer breaks off, the repeated request asks for less thinking. The search for missing stories uses all parallel requests you allow.
- Jira and Xray: results of closed test executions are kept for 30 minutes, so releases and test runs need fewer requests. "Read Jira again" still reads everything.
- Fixed: an error on Problems of the products when it was clicked while reading. Diagnostics no longer repeats lines of the AI server check or the note about a missing field. Required fields without a value are a note, not a warning.
- Wording: one spelling (analyze, behavior, color) and one name for the same thing on all pages, for example "NCRs and bugs" and "Report NCR…".

### Türkçe
- Başarılı testte NCR: test başarılı olsa da fark ettiğiniz bir sorunu test koşumunun listesinden, testi koşarken ve küçük pencereden bildirin. Düşük bir önem derecesi önerilir, açıklamada testin başarılı olduğu yazar ve sonucu Başarılı kalır.
- NCR ile başarılı: böyle bir testte Başarılı sonucunun yanında "NCR açık" yazar, hikâyesinde de. Test koşumlarında bunlar için bir filtre var. Başarısız sayılmazlar.
- NCR doğrulama: "ilgi bekliyor" sayısı, sorunu tekrarlayan veya düzeltici faaliyeti zayıf olan NCR'leri sayar. Yalnızca doğrulama testi olmayanlar ayrı sayılır. Daha uzun açıklamalar bütün olarak gönderilir.
- Yapay zekâ sunucusu: düşünme düzeyini reddederse uygulama yaygın başka bir biçimi de dener. Uzun bir yanıt yarıda kesilirse yinelenen istek daha az düşünme ister. Eksik hikâye araması, izin verdiğiniz tüm paralel istekleri kullanır.
- Jira ve Xray: kapalı test koşumlarının sonuçları 30 dakika saklanır, böylece sürümler ve test koşumları daha az istek gerektirir. "Jira'yı yeniden oku" yine her şeyi okur.
- Düzeltildi: ürünlerin Sorunlar görünümüne okuma sürerken tıklanınca çıkan hata. Tanılama, yapay zekâ sunucusu kontrolünün satırlarını ve eksik alan notunu artık yinelemez. Değeri olmayan zorunlu alanlar uyarı değil, nottur.
- Metinler: İngilizcede tek yazım ve tüm sayfalarda aynı şey için tek ad, örneğin "NCR ve hatalar" ve "NCR bildir…".

## 1.11.0
- Five Portfolio pages in place of ten: Overview, Releases, Projects, Products and Team. Nothing is gone: old links, notifications and saved places open the right page and view.
- Projects are grouped by family or by customer, or listed one by one. "Families" and "Customers" are not pages of the menu any more: select the name of a family or a customer in the list for its own page, with everything it had.
- Products has three views, for all products or for one: Capabilities, Requests (was "Requests to products") and Problems (was "Impact of problems"). The selected product stays when you change the view.
- "Status report" is now a button on the Overview and on Projects. "Team and test runs" is now called "Team". The key figures of the Overview are one line that opens.
- The page of a release has two new checks. "Requirements are verified" counts the requirements of your specifications that have a story in this release. "Standards are met" counts the clauses that apply. Both only advise, except when one of their tests failed.
- Requirements without any story are named and not counted. A standard counts for every release of the project; "Leave out" takes it out of one release. The sign-off report has the figures of each document.
- The status on one page, for managers: is it ready and why, the key figures, what is in the way and who has it, the next releases, and what changed. As Word or PDF, in English or Turkish, for a release (Report) and for the Portfolio, a product, project, family or customer (Status report, Download).

### Türkçe
- On yerine beş Portföy sayfası: Genel bakış, Sürümler, Projeler, Ürünler ve Ekip. Hiçbir şey kaybolmadı: eski bağlantılar, bildirimler ve kayıtlı yerler doğru sayfayı ve görünümü açar.
- Projeler aileye veya müşteriye göre gruplanır ya da tek tek listelenir. "Aileler" ve "Müşteriler" artık menüde ayrı sayfa değil: listede bir ailenin veya müşterinin adını seçince, önceki içeriğinin tamamıyla kendi sayfası açılır.
- Ürünler sayfasının, tüm ürünler ya da tek bir ürün için üç görünümü var: Yetenekler, İstekler (önceden "Ürünlerden istekler") ve Sorunlar (önceden "Sorunların etkisi"). Görünüm değişince seçilen ürün korunur.
- "Durum raporu" artık Genel bakışta ve Projeler sayfasında bir düğme. "Ekip ve test koşumları" sayfasının adı artık "Ekip". Genel bakışın temel göstergeleri, açılan tek bir satırda.
- Sürüm sayfasında iki yeni kontrol var. "Gereksinimler doğrulandı", şartnamelerinizin bu sürümde hikâyesi olan gereksinimlerini sayar. "Standartlar sağlandı", geçerli maddeleri sayar. Testlerinden biri başarısız olmadıkça ikisi de yalnızca tavsiye niteliğindedir.
- Hiç hikâyesi olmayan gereksinimler ayrıca belirtilir, sayılmaz. Bir standart projenin her sürümü için sayılır; "Kapsam dışı bırak" onu tek bir sürümden çıkarır. Onay raporunda her belgenin sayıları yer alır.
- Yöneticiler için tek sayfada durum: hazır mı ve neden, temel göstergeler, engeller ve kimde oldukları, sıradaki sürümler ve nelerin değiştiği. Word veya PDF olarak, İngilizce ya da Türkçe; bir sürüm için (Rapor) ve Portföy, bir ürün, proje, aile veya müşteri için (Durum raporu, İndir).

## 1.10.0
- Nine project pages in place of 17: Overview, To review, Documents, Stories, Tests, Test runs, NCRs, Knowledge and Check Jira data. Nothing is gone: old links, notifications and saved places open the right page and view.
- Overview has three views: what is in work, what is finished (ended sprints and released versions with their figures and sign-off), and "Compare releases". A sprint or a release opens on its own page below it.
- One page for a release, in place of "Tests for a release" and "Release sign-off". The first line says "Ready to sign off" or "Not ready yet" and why. Each check shows what is there now, whom the open issues are assigned to in Jira, and one button. Failed tests are split into those that wait for a fix and those that can be tested again.
- The release page also shows its stories with what each one needs, its test runs with the recommended tests, and its open NCRs and bugs. "Sign off…", "Plan a test run…" and the reports are at the top.
- To review, in place of "Test drafts": everything the AI has drafted in one list, grouped by where it comes from. This includes the stories and tests of specifications and missing stories. A specification shows the same drafts on its own page.
- Documents, in place of "Specifications" and "Standards": one list with the step each document is at, a search in the text of all documents, and "Add a document". The library of standards is at the end of the page.
- Stories, in place of "Test coverage", "Missing stories" and "Stories without an epic": the coverage of every story, with "No story yet" and "No epic" as views.
- Knowledge lists all open questions in one place: those of the AI about the project, what a standard does not specify, and what a specification leaves open.
- Check Jira data has "Field corrections" and "Missing links" as two views. The test repository is now called "Tests".

### Türkçe
- 17 yerine dokuz proje sayfası: Genel bakış, İncelenecekler, Belgeler, Hikâyeler, Testler, Test koşumları, NCR'ler, Proje bilgisi ve Jira verilerini kontrol et. Hiçbir şey kaybolmadı: eski bağlantılar, bildirimler ve kayıtlı yerler doğru sayfayı ve görünümü açar.
- Genel bakışın üç görünümü var: üzerinde çalışılanlar, bitenler (sayıları ve onaylarıyla sona eren sprint'ler ve yayımlanan sürümler) ve "Sürümleri karşılaştır". Bir sprint veya sürüm, bunun altında kendi sayfasında açılır.
- "Sürüm için testler" ve "Sürüm onayı" yerine tek sürüm sayfası. İlk satır "Onaya hazır" veya "Henüz hazır değil" der ve nedenini belirtir. Her kontrol şu anki durumu, açık kayıtların Jira'da kime atandığını ve tek bir düğme gösterir. Başarısız testler, düzeltme bekleyenler ve yeniden koşulabilecekler olarak ayrılır.
- Sürüm sayfası ayrıca hikâyelerini her birinin ihtiyacıyla, test koşumlarını önerilen testlerle ve açık NCR'leri ile hatalarını gösterir. "Onayla…", "Test koşumu planla…" ve raporlar üsttedir.
- "Test taslakları" yerine İncelenecekler: yapay zekânın yazdığı her şey, geldiği yere göre gruplanmış tek listede. Şartnamelerin hikâye ve testleri ile eksik hikâyeler de buradadır. Bir şartname aynı taslakları kendi sayfasında da gösterir.
- "Şartnameler" ve "Standartlar" yerine Belgeler: her belgenin bulunduğu adımı gösteren tek liste, tüm belgelerin metninde arama ve "Belge ekle". Standart kitaplığı sayfanın sonundadır.
- "Test kapsamı", "Eksik hikâyeler" ve "Epiği olmayan hikâyeler" yerine Hikâyeler: her hikâyenin kapsamı; "Hikâyesi yok" ve "Epik yok" birer görünümdür.
- Proje bilgisi tüm açık soruları tek yerde listeler: yapay zekânın proje hakkındaki soruları, bir standardın belirtmedikleri ve bir şartnamenin açık bıraktıkları.
- Jira verilerini kontrol et sayfasında "Alan düzeltmeleri" ve "Eksik bağlantılar" iki görünümdür. Test deposunun adı artık "Testler".

## 1.9.0
- Sprint page: every story shows where it stands (text, tests, run, passed) and the one thing it needs next, with its button. When the text of a story changes, its tests are to be checked; this is noticed when the page is opened, without a new analysis.
- After a failed test the story waits until its NCR or bug is resolved. Then the sprint page and Home say "test again". Stories that wait for a fix and stories that need nothing are listed separately.
- "Test executions" is now "Test runs": the executions are grouped by the sprint or release they are for, each with who runs it, its results and "Start" or "Continue". There is a list of all failed tests with what is known of each, and a list of finished runs.
- "Plan a test run", one place for it: choose the tests for a sprint or release, of a folder or test set, failed tests, the tests of an NCR, or single tests, then the person and the date. All pages that start a run open it with their tests chosen. The app asks before it creates anything in Jira.
- Split a run between several people: each person gets a test execution, and the tests of a story stay together.
- A test run opens with the tests that are still to do and "Run the next test". A test whose story changed says "Check the test first". Tests can be added to an open run.
- One test: when its story changed, the page shows what is different, with "The test still fits" and "Update with AI". Its results are listed by test run. Tests ticked in the test repository can be planned as a run.
- Home starts with "Your work now": your test runs with tests to run, your failed tests that can be tested again, and drafts to review. "My projects" shows what needs attention in each project.

### Türkçe
- Sprint sayfası: her hikâye ne durumda olduğunu (metin, testler, koşum, başarılı) ve sıradaki tek işi düğmesiyle gösterir. Bir hikâyenin metni değişince testleri kontrol edilmelidir; bu, yeni bir analiz olmadan sayfa açılınca fark edilir.
- Başarısız bir testten sonra hikâye, NCR'si veya hatası çözülene kadar bekler. Sonra sprint sayfası ve Ana sayfa "yeniden test edin" der. Düzeltme bekleyen hikâyeler ve bir şey gerekmeyen hikâyeler ayrı listelenir.
- Test koşumları sayfası: koşumlar, ait oldukları sprint veya sürüme göre gruplanır; her birinde kimin koştuğu, sonuçları ve "Başlat" veya "Devam et" vardır. Tüm başarısız testler, her biri hakkında bilinenlerle bir listede; biten koşumlar ayrı bir listededir.
- "Test koşumu planla", bunun tek yeri: bir sprint veya sürümün, bir klasörün veya test setinin, bir NCR'nin testlerini, başarısız testleri ya da tek tek testleri seçin, sonra kişiyi ve tarihi. Koşum başlatan tüm sayfalar burayı kendi testleri seçili olarak açar. Uygulama Jira'da bir şey oluşturmadan önce sorar.
- Bir koşumu birkaç kişi arasında paylaştırın: her kişi bir test koşumu alır ve bir hikâyenin testleri bir arada kalır.
- Bir test koşumu, henüz yapılacak testlerle ve "Sıradaki testi koş" ile açılır. Hikâyesi değişen test "Önce testi kontrol edin" der. Açık bir koşuma test eklenebilir.
- Tek test: hikâyesi değiştiyse sayfa neyin farklı olduğunu "Test hâlâ uygun" ve "Yapay zekâ ile güncelle" ile gösterir. Sonuçları test koşumlarına göre listelenir. Test deposunda işaretlenen testler bir koşum olarak planlanabilir.
- Ana sayfa "Şimdi yapacaklarınız" ile başlar: koşulacak testi olan koşumlarınız, yeniden test edilebilecek başarısız testleriniz ve incelenecek taslaklar. "Projelerim", her projede ilgilenilmesi gerekenleri gösterir.

## 1.8.0
- Project overview, what is in work: the active sprints and the open releases as two lists, each with the stories that have a test, the test results and what is needed. "Open" goes to the page of that sprint or release. What needs nothing now is one line; releases without a date are listed as well.
- Specifications and standards on the overview: each one in work with its step, for example "3 of 6 · Review", and what can be done now. "Continue" opens it at that step. It leaves the list when everything that applies has passed, and returns with a failed test or a new version.
- Six clear steps for a standard (Scope, Design tests, Review, Add to Jira, Run, Conformance) and for a specification (Requirements, Stories, Tests, Add to Jira, Run, Result). The steps are no gates: with 10 of 24 tests approved, these 10 can go to Jira.
- "What you can do now" on every step: at most three things, the most important one first, each with its button.
- Specifications, new step "Result": every requirement with its stories, its tests and their last results.
- A new version or edition: only what changed goes through the steps again. Tests that passed for an earlier text count as "To check" until you confirm or renew them.
- AI tasks are visible on every page: "2 AI tasks" at the top shows what runs in all projects, how far it is, and lets you cancel it.
- "Add to Jira" from a standard creates only the approved tests of that standard, not all approved drafts of the project.

### Türkçe
- Proje genel bakışı, üzerinde çalışılanlar: aktif sprint'ler ve açık sürümler iki ayrı listede; her birinde testi olan hikâyeler, test sonuçları ve yapılması gerekenler. "Aç", o sprint'in veya sürümün sayfasına gider. Şu an bir şey gerekmeyenler tek satırdadır; tarihi olmayan sürümler de listelenir.
- Genel bakışta şartnameler ve standartlar: üzerinde çalışılan her belge, adımıyla (örneğin "3 / 6 · İncele") ve şimdi yapılabileceklerle birlikte. "Devam et" belgeyi o adımda açar. Geçerli olan her şey başarılı olunca listeden çıkar; başarısız bir testle veya yeni bir sürümle geri gelir.
- Bir standart için altı açık adım (Kapsam, Testleri tasarla, İncele, Jira'ya ekle, Koş, Uygunluk) ve bir şartname için altı adım (Gereksinimler, Hikâyeler, Testler, Jira'ya ekle, Koş, Sonuç). Adımlar birbirini beklemez: 24 testin 10'u onaylandıysa bu 10 test Jira'ya eklenebilir.
- Her adımda "Şimdi yapabilecekleriniz": en fazla üç iş, en önemlisi önce, her biri kendi düğmesiyle.
- Şartnamelerde yeni adım "Sonuç": her gereksinim, hikâyeleri, testleri ve son sonuçlarıyla.
- Yeni bir sürüm veya baskı: yalnızca değişenler adımlardan yeniden geçer. Önceki metin için başarılı olan testler, siz onaylayana veya yenileyene kadar "Kontrol edilecek" sayılır.
- Yapay zekâ işleri her sayfada görünür: üstteki "2 yapay zekâ işi", tüm projelerde neyin çalıştığını ve ne kadar ilerlediğini gösterir; oradan iptal edebilirsiniz.
- Bir standarttan "Jira'ya ekle", projenin tüm onaylı taslaklarını değil, yalnızca o standardın onaylı testlerini oluşturur.

## 1.7.1
- Same number everywhere: "Stories with a test" in a project no longer counts bugs, so it follows the same rule as the Portfolio. Bugs are shown separately. The new figure appears after the next analysis.
- Tests made from a standard are no longer listed as "Not linked to a story".
- Checking whether a model reads images no longer appears as "AI requests without an answer".
- The numbers in the menu are shown as soon as a project is opened, not only after its pages were opened.

### Türkçe
- Her yerde aynı sayı: projedeki "Testi olan hikâyeler" artık hataları saymaz ve Portföy ile aynı kuralı izler. Hatalar ayrı gösterilir. Yeni değer bir sonraki analizden sonra görünür.
- Bir standarttan oluşturulan testler artık "Bir hikâyeye bağlı değil" olarak listelenmez.
- Bir modelin görüntü okuyup okumadığının denetlenmesi artık "Yanıtsız yapay zekâ istekleri" olarak görünmez.
- Menüdeki sayılar, sayfalar açıldıktan sonra değil, proje açılır açılmaz gösterilir.

## 1.7.0
- Settings, new order: each setting is where you look for it. "Jira" has only the connection; issue types and fields are under "Your Jira" (stories, tests, NCRs and severity, links, statuses), and new tests have two pages: how they are written and how they are created in Jira.
- Settings for the AI: "AI server" is only the connection, with the key next to the address. The models are on one page and are chosen from a list; speed, limits and quota are on another.
- Simpler pages: one line of help per setting with "Read more" for the rest, rarely used settings under "Advanced", and only the settings that apply to your Jira and your models.
- "Save settings" is active only after a change, and "Discard changes" takes your changes back. A mark in the menu shows that Jira or the AI server is not set up yet.

### Türkçe
- Ayarlar, yeni düzen: her ayar arayacağınız yerde. "Jira" yalnızca bağlantıyı içerir; kayıt türleri ve alanlar "Jira yapınız" altındadır (hikâyeler, testler, NCR'ler ve önem derecesi, bağlantılar, durumlar). Yeni testlerin iki sayfası var: nasıl yazıldıkları ve Jira'da nasıl oluşturuldukları.
- Yapay zekâ ayarları: "Yapay zekâ sunucusu" yalnızca bağlantıdır, anahtar adresin yanındadır. Modeller tek sayfadadır ve listeden seçilir; hız, sınırlar ve kota ayrı bir sayfadadır.
- Daha sade sayfalar: her ayarda tek satır açıklama, gerisi için "Devamını oku"; az kullanılan ayarlar "Gelişmiş" altında; yalnızca Jira'nız ve modelleriniz için geçerli olan ayarlar gösterilir.
- "Ayarları kaydet" yalnızca bir değişiklikten sonra etkindir, "Değişikliklerden vazgeç" değişiklikleri geri alır. Menüdeki bir işaret, Jira'nın veya yapay zekâ sunucusunun henüz kurulmadığını gösterir.

## 1.6.0
- Small window, report an NCR beside your product: "Report NCR…" after a failed step opens the report in the small window. The AI fills it in from the step and your sentence, and your pictures are attached.
- It shows the title, type, severity and what happened. The other fields are under "Show all fields". The app asks before it creates the NCR in Jira.
- "Later" keeps the draft so that you can finish the test first. Drafts left for later are listed at the end of the run, and on the page "Run tests" in the big window.

### Türkçe
- Küçük pencere, ürününüzün yanında NCR bildirme: başarısız bir adımdan sonra "NCR bildir…", bildirimi küçük pencerede açar. Yapay zekâ onu adımdan ve cümlenizden doldurur, resimleriniz eklenir.
- Başlığı, türü, önem derecesini ve ne olduğunu gösterir. Diğer alanlar "Tüm alanları göster" altındadır. Uygulama, NCR'yi Jira'da oluşturmadan önce sorar.
- "Daha sonra" taslağı saklar; böylece önce testi bitirebilirsiniz. Sonraya bırakılan taslaklar koşumun sonunda ve büyük penceredeki "Testleri koş" sayfasında listelenir.

## 1.5.0
- Small window for running tests: on the page "Run tests", "Small window" opens a window that stays above the others, so you can use your product beside it. It is part of the desktop app.
- It shows one step at a time with its test data and expected result. "Pass" goes to the next step, "Fail" asks what happened. It can be made as small as one line.
- "Screenshot" opens the snipping tool of Windows and adds the picture to the step. Ctrl+V works as well.
- The small and the big window use the same results. Xray gets them when you send them, and the app asks first.

### Türkçe
- Test koşmak için küçük pencere: "Testleri koş" sayfasındaki "Küçük pencere", diğer pencerelerin üzerinde kalan bir pencere açar; ürününüzü yanında kullanabilirsiniz. Masaüstü uygulamasında bulunur.
- Her seferinde tek bir adımı, test verisi ve beklenen sonucuyla gösterir. "Başarılı" sonraki adıma geçer, "Başarısız" ne olduğunu sorar. Tek satıra kadar küçültülebilir.
- "Ekran görüntüsü" Windows'un ekran alıntısı aracını açar ve resmi adıma ekler. Ctrl+V de çalışır.
- Küçük ve büyük pencere aynı sonuçları kullanır. Sonuçlar Xray'e siz gönderdiğinizde gider ve uygulama önce sorar.

## 1.4.0
- Test repository, change several tests with one request: select the tests and choose "Change with AI…". Write once what should be different, for example that a button has a new name.
- The changes of each test are shown first. Untick what you do not want, then save the rest to Jira together. Tests that need no change stay as they are.
- About five tests share one AI request. The app shows the number of requests before it starts, and you can stop at any time.

### Türkçe
- Test deposu, birden çok testi tek istekle değiştirme: testleri seçip "Yapay zekâ ile değiştir…" düğmesine basın. Neyin farklı olması gerektiğini bir kez yazın, örneğin bir düğmenin adının değiştiğini.
- Her testin değişiklikleri önce gösterilir. İstemediklerinizin işaretini kaldırın, kalanları birlikte Jira'ya kaydedin. Değişiklik gerekmeyen testler olduğu gibi kalır.
- Yaklaşık beş test tek bir yapay zekâ isteğini paylaşır. Uygulama istek sayısını başlamadan önce gösterir; istediğiniz zaman durdurabilirsiniz.

## 1.3.0
- Test repository, change a test with AI: write under the steps what should be different, for example "the button is now called Sign in", or use a suggestion such as "Compare with the story". The changes appear in the steps with the old text below. Nothing is saved to Jira until you select "Save to Jira…".
- Undo for each step: a changed, new or removed step can be put back on its own, also after a change by hand.
- Tests without steps: the AI writes the first steps from the title, the description and the story.
- "Propose new steps" for a changed story shows its result in the same way.
- Preconditions of a test can be edited when Jira has a text field for them.

### Türkçe
- Test deposu, testi yapay zekâ ile değiştirme: adımların altına neyin farklı olması gerektiğini yazın, örneğin "düğmenin adı artık Oturum aç", ya da "Hikâyeyle karşılaştır" gibi bir öneriyi kullanın. Değişiklikler, eski metin altında olacak şekilde adımlarda görünür. "Jira'ya kaydet…" seçilene kadar Jira'ya hiçbir şey kaydedilmez.
- Her adım için geri alma: değiştirilen, yeni veya çıkarılan bir adım tek başına geri alınabilir; elle yapılan değişikliklerden sonra da.
- Adımsız testler: yapay zekâ ilk adımları başlıktan, açıklamadan ve hikâyeden yazar.
- Değişen bir hikâye için "Yeni adımlar öner" sonucunu aynı şekilde gösterir.
- Jira'da bunun için bir metin alanı varsa testin ön koşulları düzenlenebilir.

## 1.2.0
- Test repository, several tests at once: select tests in the list, then move them to a folder, add them to a test set, change priority, labels or components, or mark them as obsolete.
- Merge two tests: choose the test to keep and tick the steps it takes over. It also gets the stories and test sets of the other test, which is marked as obsolete. Nothing is deleted.
- Mark as obsolete: one button on a test sets the label in Jira after you confirm. The app names the stories that no other test verifies. "Use again…" removes the label.

### Türkçe
- Test deposu, birden fazla test: listede testleri seçin, ardından klasöre taşıyın, test setine ekleyin, öncelik, etiket veya bileşenlerini değiştirin ya da geçersiz olarak işaretleyin.
- İki testi birleştirme: kalacak testi seçin ve devralacağı adımları işaretleyin. Kalan test, diğer testin hikâyelerini ve test setlerini de alır; diğer test geçersiz olarak işaretlenir. Hiçbir şey silinmez.
- Geçersiz olarak işaretleme: testteki tek düğme, onayınızdan sonra Jira'da etiketi ekler. Uygulama, başka hiçbir testin doğrulamadığı hikâyeleri belirtir. "Yeniden kullan…" etiketi kaldırır.

## 1.1.0
- New page "Test repository": all tests of the project in one place, to find, edit and maintain them. It replaces Test sets, Test maintenance and Automation in the menu.
- Folders: kept in the app, so no permission in Xray is needed. The app suggests folders from the components and epics of your tests. Colleagues get them with the project knowledge file.
- Edit a test in the app: title, steps, priority, components and labels. All changes are shown before they are written to Jira.
- Needs attention: tests whose story changed, that fail, are nearly the same or are not linked, each with its next step.
- Obsolete tests: tests with the label "obsolete" are hidden and no longer count as coverage. They stay in Jira.

### Türkçe
- Yeni sayfa "Test deposu": projenin tüm testleri bulmak, düzenlemek ve güncel tutmak için tek yerde. Menüdeki Test setleri, Test bakımı ve Otomasyon sayfalarının yerini alır.
- Klasörler: uygulamada saklanır, bu yüzden Xray'de yetki gerekmez. Uygulama, testlerinizin bileşenlerinden ve epiklerinden klasör önerir. Ekip arkadaşlarınız klasörleri proje bilgisi dosyasıyla alır.
- Testi uygulamada düzenleme: başlık, adımlar, öncelik, bileşenler ve etiketler. Tüm değişiklikler Jira'ya yazılmadan önce gösterilir.
- İlgilenilmesi gerekenler: hikâyesi değişen, başarısız olan, neredeyse aynı olan veya bağlı olmayan testler, her biri sıradaki adımıyla.
- Geçersiz testler: "obsolete" etiketli testler gizlenir ve artık kapsama sayılmaz. Jira'da kalırlar.

## 1.0.1
- Changing the status in Jira: when your Jira requires more fields than it announces (for example a verification method or comments), the app now asks for them and sends the change again. The next time they are in the dialog from the start.
- Jira answers "429 Too Many Requests": the app now keeps to the rate that your Jira allows instead of asking again at once.
- Fewer requests to Jira: pages that need the same data at the same time read it once.

### Türkçe
- Jira'da durum değiştirme: Jira'nız bildirdiğinden fazla alan istediğinde (örneğin doğrulama yöntemi veya yorumları) uygulama artık bu alanları soruyor ve değişikliği yeniden gönderiyor. Bir sonraki seferde bu alanlar pencerede baştan yer alıyor.
- Jira "429 Too Many Requests" yanıtı verdiğinde uygulama artık hemen yeniden sormak yerine Jira'nızın izin verdiği hıza uyuyor.
- Jira'ya daha az istek: aynı veriye aynı anda ihtiyaç duyan sayfalar bu veriyi bir kez okuyor.

## 1.0.0
- Menu of a project: follows the work: Define, Design tests, Run tests, Release. Pages that are needed rarely are under "More", which is closed at first.
- NCRs: one page in place of two. It lists the resolved NCRs whose fix is not verified and the open ones; after "Check resolved NCRs" the findings and the verification tests are in the details of each NCR.
- Stories: open a story in Test coverage or Sprint to see its tests with their last results, its NCRs and bugs, and its release side by side. "Plan a test run…" puts its tests into a test execution.
- Portfolio overview: starts with the question whether the next releases will be ready, with the next releases, what needs attention and the figures of the former status summary. The relations of products and projects follow below.
- Names: the state of a story has the same name on every page: No test, Tests not linked, Weakly covered, Partly covered, Well covered.
- Release sign-off: the list of stories without a test says which of them have tests that are only not linked.

### Türkçe
- Proje menüsü: işin akışını izler: Tanımla, Testleri tasarla, Testleri koş, Sürüm. Seyrek kullanılan sayfalar, başta kapalı olan "Diğer" başlığı altındadır.
- NCR'ler: iki sayfa yerine tek sayfa. Çözülmüş ama düzeltmesi doğrulanmamış NCR'leri ve açık olanları listeler; "Çözülen NCR'leri kontrol et" sonrasında bulgular ve doğrulama testleri her NCR'nin ayrıntılarında yer alır.
- Hikâyeler: Test kapsamı veya Sprint sayfasında bir hikâyeyi açtığınızda testleri son sonuçlarıyla, NCR ve hataları ve sürümü yan yana görünür. "Test koşumu planla…" testlerini bir test koşumuna ekler.
- Portföy genel bakışı: sıradaki sürümlerin hazır olup olmayacağı sorusuyla başlar; sıradaki sürümleri, ilgilenilmesi gerekenleri ve önceki durum özetinin rakamlarını gösterir. Ürün ve proje ilişkileri bunların altındadır.
- Adlar: bir hikâyenin durumu her sayfada aynı adı taşır: Test yok, Testler bağlı değil, Zayıf kapsanmış, Kısmen kapsanmış, İyi kapsanmış.
- Sürüm onayı: testi olmayan hikâyeler listesi, hangilerinin testlerinin yalnızca bağlı olmadığını belirtir.

## 0.99.2
- After an action: the app now offers the next step. New tests can be added to a test execution, a new test execution can be run at once, and after results are sent, failed tests without a bug or NCR are named with a button to report them.
- Test coverage: a story counts as tested as soon as a test is created for it or linked with it in the app, in the coverage, the overviews and the Portfolio. A new analysis is not needed. Undoing the link takes it back.
- Test coverage: "Review drafts" is only shown for drafts that still wait, not for those already in Jira.
- What to do next: also lists failed tests, overdue test executions and a release that is near, late or at risk, on the project page and on Home.
- New test executions: assignee, due date and test plan can be chosen when creating one. New tests can also join an open test execution.
- NCRs: the details name the linked issues and the tests. A resolved NCR can be tested again or marked as verified from there, and "Check resolved NCRs" starts the check at once.
- Running tests: one Back button, which leads to the test execution.

### Türkçe
- Bir işlemden sonra: uygulama artık sonraki adımı öneriyor. Yeni testler bir test koşumuna eklenebilir, yeni bir test koşumu hemen koşulabilir; sonuçlar gönderildikten sonra hata veya NCR kaydı olmayan başarısız testler, bildirme düğmesiyle birlikte gösterilir.
- Test kapsamı: uygulamada bir hikâye için test oluşturulduğunda veya bağlandığında hikâye kapsamda, genel bakışlarda ve Portföy'de hemen testli sayılır. Yeni bir analiz gerekmez. Bağlantı geri alınırsa bu da geri alınır.
- Test kapsamı: "Taslakları incele" yalnızca hâlâ bekleyen taslaklar için gösterilir, Jira'da olanlar için gösterilmez.
- Sıradaki işler: proje sayfasında ve Ana sayfada başarısız testler, geciken test koşumları ve yaklaşan, geciken veya risk altındaki sürüm de listelenir.
- Yeni test koşumları: oluştururken atanan kişi, bitiş tarihi ve test planı seçilebilir. Yeni testler açık bir test koşumuna da eklenebilir.
- NCR'ler: ayrıntılarda bağlı kayıtlar ve testler gösterilir. Çözülmüş bir NCR buradan yeniden test edilebilir veya doğrulandı olarak işaretlenebilir; "Çözülen NCR'leri kontrol et" kontrolü hemen başlatır.
- Test koşma: test koşumuna dönen tek bir Geri düğmesi var.

## 0.99.1
- Simpler pages: each page shows one headline, one list and the next step. Figures and explanations that are not needed to decide what to do are in the details of a row, behind "Filter", or in a closed section at the end of the page.
- Lists: one line per entry with its title, status and next step. Click a line for the details.
- Filters: a selection box and a "Filter" button on the same line as the search. A number on the button shows how many filters are set.
- Menu: narrower, so that all pages of a project are visible at once. The ☰ button at the top left hides the menu, and the app remembers it. The top bar and the page heads are smaller.
- Project overview: the share of stories with a test and what to do next. The list of all pages is gone, because the menu has it.
- Release sign-off: the recommended decision and its reasons first, all lists closed below.
- Portfolio: three figures and the three most important key points on the overview, fewer columns in the tables, and the reasons of a status in one line. "Set up" and "More" hold the settings and exports.

### Türkçe
- Daha sade sayfalar: her sayfa tek bir başlık, tek bir liste ve sıradaki adımı gösterir. Ne yapılacağına karar vermek için gerekmeyen rakamlar ve açıklamalar satırın ayrıntılarında, "Filtre" düğmesinde veya sayfanın sonundaki kapalı bölümdedir.
- Listeler: her kayıt başlığı, durumu ve sıradaki adımıyla tek satırdır. Ayrıntılar için satıra tıklayın.
- Filtreler: aramayla aynı satırda bir seçim kutusu ve bir "Filtre" düğmesi. Düğmedeki sayı kaç filtrenin seçili olduğunu gösterir.
- Menü: daha dar, böylece bir projenin tüm sayfaları aynı anda görünür. Sol üstteki ☰ düğmesi menüyü gizler ve uygulama bunu hatırlar. Üst çubuk ve sayfa başlıkları küçüldü.
- Proje genel bakışı: testi olan hikâyelerin oranı ve sıradaki işler. Tüm sayfaların listesi kalktı, çünkü menüde zaten var.
- Sürüm onayı: önce önerilen karar ve nedenleri, tüm listeler altta kapalı.
- Portföy: genel bakışta üç rakam ve en önemli üç nokta, tablolarda daha az sütun, durumun nedenleri tek satırda. Ayarlar ve dışa aktarma "Kurulum" ve "Diğer" altındadır.

## 0.99.0
- New layout: Home, Project and Portfolio are at the top, their pages in one menu on the left. There are no tabs and views inside each other any more, and every page has one name everywhere, for example "Test coverage" instead of "Report".
- Back: each page has a Back button that returns to what was open before, also from an item or another project. The head of the page shows where you are and what the page is for.
- Project overview: a new start page for each project with its figures, what to do next with a button for each item, and all its pages with a short explanation. "Analyze all stories again" is there too.
- Actions: the "⋯" menus are gone. The most important actions are buttons with words, the others are under "More". A row opens when you click it, "↗" marks links that open Jira, and buttons ending in "…" ask before they do something.
- Test coverage: one line per story. Click it for what is not tested yet, its tests and its NCRs. Test drafts: a title opens the draft; Approve and Reject are always visible.
- Portfolio: one Compare button. A dialog asks whether to compare what is new, everything or certain projects, and shows the number of AI requests. The overview shows the most important key points first.
- Settings: one page per topic instead of one long page, with a search over all settings. Entries that are not saved yet are kept when you open another page.

### Türkçe
- Yeni düzen: Ana sayfa, Proje ve Portföy üstte, sayfaları solda tek bir menüde. Artık iç içe sekmeler ve görünümler yok ve her sayfanın her yerde tek bir adı var, örneğin "Rapor" yerine "Test kapsamı".
- Geri: her sayfada, bir kayıttan veya başka bir projeden de olsa, önceden açık olana dönen bir Geri düğmesi var. Sayfanın başlığı nerede olduğunuzu ve sayfanın ne işe yaradığını gösterir.
- Proje genel bakışı: her proje için rakamlarını, her biri için bir düğmeyle sıradaki işleri ve kısa açıklamalarıyla tüm sayfalarını gösteren yeni bir başlangıç sayfası. "Tüm hikâyeleri yeniden analiz et" de burada.
- İşlemler: "⋯" menüleri kalktı. En önemli işlemler yazılı düğmelerdir, diğerleri "Diğer" altındadır. Bir satır tıklanınca açılır, "↗" Jira'yı açan bağlantıları gösterir ve "…" ile biten düğmeler işlemden önce sorar.
- Test kapsamı: hikâye başına bir satır. Henüz test edilmeyenler, testleri ve NCR'leri için satıra tıklayın. Test taslakları: başlık taslağı açar; Onayla ve Reddet her zaman görünür.
- Portföy: tek bir Karşılaştır düğmesi. Bir pencere yenilerin mi, hepsinin mi yoksa belirli projelerin mi karşılaştırılacağını sorar ve yapay zekâ isteklerinin sayısını gösterir. Genel bakış önce en önemli noktaları gösterir.
- Ayarlar: tek uzun sayfa yerine konu başına bir sayfa ve tüm ayarlarda arama. Henüz kaydedilmeyen girişler başka bir sayfa açıldığında korunur.

## 0.98.5
- AI server, thinking level: after a single refusal by the server, the app left out the level (Low, Medium, High) for 14 days, and the model thought as much as it does by default. The app now tries the nearest level and another way of sending it, and keeps a level that has worked before. It is tried again after this update.
- Diagnostics: shows how much of the answers was thinking, how many requests were sent without the thinking level that is set, and what the server said about it.
- AI answers that break off: a request about several entries is now split and asked again. Before, all of its entries stayed without an answer after three attempts.
- Diagnostics, detailed recording: no more lines about entries that were left out when nothing was missing.

### Türkçe
- Yapay zekâ sunucusu, düşünme düzeyi: sunucu düzeyi (Düşük, Orta, Yüksek) bir kez reddettiğinde uygulama onu 14 gün boyunca göndermiyordu ve model varsayılan ölçüde düşünüyordu. Uygulama artık en yakın düzeyi ve başka bir gönderme biçimini dener, daha önce çalışan bir düzeyi korur. Bu güncellemeden sonra düzey yeniden denenir.
- Tanılama: yanıtların ne kadarının düşünme olduğunu, kaç isteğin ayarlanan düşünme düzeyi olmadan gönderildiğini ve sunucunun bu konuda ne dediğini gösterir.
- Yarıda kesilen yapay zekâ yanıtları: birden çok kayıt içeren bir istek artık bölünerek yeniden sorulur. Önceden üç denemeden sonra isteğin tüm kayıtları yanıtsız kalıyordu.
- Tanılama, ayrıntılı kayıt: eksik bir şey olmadığında, atlanan kayıtlarla ilgili satırlar artık yazılmaz.

## 0.98.4
- Portfolio, comparison: shorter and fewer repeated AI requests. The AI now gets the list of all capabilities as a whole, up to a third of the context window set in Settings. Before, a long list was split and each requirement was asked about with every part.
- Portfolio, comparison: fewer requirements go into one request (20 instead of 30, 40 instead of 60 for the list), and still fewer after an answer that left some out. Diagnostics shows how many had to be asked again.
- Portfolio, comparison: choosing the likely capabilities from the list now counts as a Short check, with its thinking level and model (Settings → AI server → Per task).
- Portfolio, comparison: a capability that several requirements of a request have in common is described once.
- Portfolio, Step by step…: the capability groups of the app are shown, not only the components and epics of Jira.

### Türkçe
- Portföy, karşılaştırma: daha kısa ve daha az yinelenen yapay zekâ istekleri. Tüm yeteneklerin listesi artık, Ayarlar'da belirtilen bağlam penceresinin üçte birine kadar, bütün olarak gönderilir. Önceden uzun bir liste bölünür ve her gereksinim her bölümle ayrı ayrı sorulurdu.
- Portföy, karşılaştırma: bir istekte daha az gereksinim bulunur (30 yerine 20, listede 60 yerine 40); bazılarını atlayan bir yanıttan sonra bu sayı daha da azalır. Tanılama, kaç gereksinimin yeniden sorulduğunu gösterir.
- Portföy, karşılaştırma: listeden olası yeteneklerin seçilmesi artık Kısa denetimler arasında yer alır ve onun düşünme düzeyi ile modelini kullanır (Ayarlar → Yapay zekâ sunucusu → İşe göre).
- Portföy, karşılaştırma: bir istekteki birden çok gereksinimin ortak yeteneği yalnızca bir kez açıklanır.
- Portföy, Adım adım…: yalnızca Jira'daki bileşenler ve epikler değil, uygulamadaki yetenek grupları da gösterilir.

## 0.98.3
- Portfolio, comparison: what a product leaves open is now also looked for in the products that it uses itself. When project A uses product B and B uses product C, a requirement that B does not provide is compared with C. A match is shown as To be checked, with the way it was found, as B may not pass the function on. Confirm the match or reject it.
- Portfolio, comparison: Compare selected projects… in the menu next to Compare compares only the projects you choose. A single project can also be compared with Compare this project in its menu.
- Portfolio, comparison: long descriptions are compared up to 6000 characters instead of 1500, and their acceptance criteria are always included. Requirements whose description was cut before are compared again once.
- Portfolio, Confirm the match: a requirement that was only found in part is now saved as Partly in the product with its delta, no longer as In the product.
- Portfolio, Step by step…: shows the search in the products behind the products as well.

### Türkçe
- Portföy, karşılaştırma: bir ürünün karşılamadığı gereksinimler artık onun kullandığı ürünlerde de aranır. A projesi B ürününü, B de C ürününü kullanıyorsa B'nin karşılamadığı bir gereksinim C ile karşılaştırılır. B bu işlevi projeye sunmuyor olabileceğinden eşleşme, nasıl bulunduğuyla birlikte Kontrol edilmeli olarak gösterilir. Eşleşmeyi onaylayın veya reddedin.
- Portföy, karşılaştırma: Karşılaştır düğmesinin yanındaki menüde bulunan Seçilen projeleri karşılaştır… yalnızca seçtiğiniz projeleri karşılaştırır. Tek bir proje, kendi menüsündeki Bu projeyi karşılaştır ile de karşılaştırılabilir.
- Portföy, karşılaştırma: uzun açıklamalar artık 1500 yerine 6000 karaktere kadar karşılaştırılır ve kabul kriterleri her zaman dahil edilir. Açıklaması daha önce kesilen gereksinimler bir kez yeniden karşılaştırılır.
- Portföy, eşleşmeyi onaylama: yalnızca bir kısmı bulunan gereksinim artık Üründe var olarak değil, farkıyla birlikte Kısmen üründe olarak kaydedilir.
- Portföy, Adım adım…: ürünlerin arkasındaki ürünlerde yapılan aramayı da gösterir.

## 0.98.2
- Portfolio, comparison: too many requirements were reported as Not in the product. A general capability, for example drawing shapes on a map, now also counts for a special kind of it, such as an assembly area. What the project adds, for example a fixed colour, is the delta. The next comparison checks all requirements that are not in the product again.
- Portfolio, comparison: some AI models return only the fields that are marked as required. The matching capabilities were not marked, so they were left out and nothing was matched, above all with a low thinking level. All fields are now required, and an answer that gives no reason is asked for again.
- Portfolio, page of a requirement: when no product provides it, the closest capability and all others it was compared with are listed. If one of them does provide it, select it with Provides it…
- Portfolio, page of a requirement: Step by step… shows how a result comes about: what was read, which capabilities the AI was given and why, what it answered, and how the app used the answer. Copy without texts copies only keys, numbers and results.
- Portfolio, comparison: when an answer of the AI contradicts itself or names no known capability, the result is now To be checked instead of Not in the product.
- Diagnostics: the report shows how many requirements and capabilities have no description, and how many answers of the AI could not be used.
- Jira, too many requests: some servers ask to wait 0 seconds. The app then used up all its tries within a second, and some test results were not read. It now waits a little longer after each try.
- Portfolio, map: no more error when the pointer is on the map while it is being drawn.

### Türkçe
- Portföy, karşılaştırma: çok fazla gereksinim Üründe yok olarak gösteriliyordu. Genel bir yetenek, örneğin haritada şekil çizme, artık onun özel bir türü için de geçerlidir, örneğin bir toplanma bölgesi. Projenin eklediği şey, örneğin sabit bir renk, farktır. Sonraki karşılaştırma, üründe olmayan tüm gereksinimleri yeniden kontrol eder.
- Portföy, karşılaştırma: bazı yapay zekâ modelleri yalnızca zorunlu olarak işaretlenen alanları döndürür. Eşleşen yetenekler işaretli olmadığından yanıta eklenmiyor ve, özellikle düşük düşünme düzeyinde, hiçbir şey eşleşmiyordu. Artık tüm alanlar zorunludur ve gerekçesi olmayan bir yanıt yeniden istenir.
- Portföy, gereksinim sayfası: gereksinimi hiçbir ürün karşılamıyorsa en yakın yetenek ve karşılaştırıldığı diğer yetenekler listelenir. İçlerinden biri karşılıyorsa Karşılıyor… ile seçin.
- Portföy, gereksinim sayfası: Adım adım… bir sonucun nasıl oluştuğunu gösterir: neyin okunduğu, yapay zekâya hangi yeteneklerin neden verildiği, ne yanıtladığı ve uygulamanın yanıtı nasıl kullandığı. Metinler olmadan kopyala yalnızca anahtarları, sayıları ve sonuçları kopyalar.
- Portföy, karşılaştırma: yapay zekânın yanıtı kendisiyle çelişirse veya bilinen bir yetenek belirtmezse sonuç artık Üründe yok yerine Kontrol edilmeli olur.
- Tanılama: rapor, kaç gereksinimin ve yeteneğin açıklaması olmadığını ve yapay zekânın kaç yanıtının kullanılamadığını gösterir.
- Jira, çok fazla istek: bazı sunucular 0 saniye beklenmesini ister. Uygulama bu durumda tüm denemelerini bir saniye içinde tüketiyor ve bazı test sonuçları okunmuyordu. Artık her denemeden sonra biraz daha uzun bekler.
- Portföy, harita: harita çizilirken imleç üzerindeyse artık hata oluşmaz.

## 0.98.1
- Portfolio, comparison: no longer stops with an internal error when one project or product has nothing new to compare and another one has, for example after a project was added.
- Test runs: when a test execution has exactly 50, 100, 150 … tests, Xray Server ends its list with a sentence. This was read as an error and the dates of the runs were lost. It is now read as the end of the list.
- Diagnostics: "Capabilities available" follows the rule under Availability. A check that needs attention names the issue type and the field, and repeated lines of the recording are shown once with their number.

### Türkçe
- Portföy, karşılaştırma: bir projede veya üründe karşılaştırılacak yeni bir şey yokken bir diğerinde olduğunda, örneğin bir proje eklendikten sonra, artık dahili hatayla durmaz.
- Test koşumları: bir test koşumunda tam 50, 100, 150 … test olduğunda Xray Server listeyi bir cümleyle bitirir. Bu cümle hata olarak okunuyor ve koşumların tarihleri kayboluyordu. Artık listenin sonu olarak okunur.
- Tanılama: "Kullanılabilir yetenekler" sayısı kullanılabilirlik ölçütüne uyar. Dikkat gerektiren bir kontrol kayıt türünü ve alanı belirtir; kaydın yinelenen satırları sayılarıyla birlikte bir kez gösterilir.

## 0.98.0
- Diagnostics: a new section in Settings shows for each task whether it worked, what is unusual about the result and what to do about it. Open a task to see the numbers of each step: what was read from Jira, what the AI was asked, what it found and what failed.
- Diagnostics after a task: when a comparison, analysis or grouping ends with something unusual, this is now shown directly below the result, for example "None of the 40 requirements was matched with a capability". Details → What happened… opens the whole record.
- Diagnostics, report for the developer: one text with settings, steps, numbers and errors to copy or save. Names, issue keys, addresses and texts from Jira are replaced by "…", and you see the text before you share it. Nothing is sent by the app.
- Diagnostics, Run the checks: tests Jira, the settings for the current project, the AI server, the embedding model and Confluence together. Detailed recording also notes every request to Jira and the form of every AI answer.
- Portfolio, How each result came about…: shows for every requirement of the last comparison which steps led to its result.
- Portfolio, Repeat the full comparison: now asks the AI about every requirement again. Until now unchanged requirements kept their earlier AI answer, so a repeat showed the same results. The same applies to Group again with AI. Manual results are still retained.
- Settings, Requests sent to the AI: the answer of the AI is shown next to the text that was sent, for the last 50 requests.

### Türkçe
- Tanılama: Ayarlar'daki yeni bölüm her işlem için düzgün çalışıp çalışmadığını, sonuçta neyin olağan dışı olduğunu ve ne yapılabileceğini gösterir. Bir işlemi açtığınızda her adımın sayılarını görürsünüz: Jira'dan ne okundu, yapay zekâya ne soruldu, ne buldu ve ne başarısız oldu.
- İşlem sonrası tanılama: bir karşılaştırma, analiz veya gruplama olağan dışı bir durumla biterse bu artık doğrudan sonucun altında gösterilir, örneğin "40 gereksinimden hiçbiri bir yetenekle eşleştirilmedi". Ayrıntılar → Ne oldu… kaydın tamamını açar.
- Tanılama, geliştirici için rapor: ayarları, adımları, sayıları ve hataları içeren, kopyalanabilen veya kaydedilebilen tek bir metin. Adlar, kayıt anahtarları, adresler ve Jira metinleri "…" ile değiştirilir; metni paylaşmadan önce görürsünüz. Uygulama hiçbir şey göndermez.
- Tanılama, Kontrolleri çalıştır: Jira'yı, açık projenin ayarlarını, yapay zekâ sunucusunu, gömme modelini ve Confluence'ı birlikte test eder. Ayrıntılı kayıt, Jira'ya giden her isteği ve her yapay zekâ yanıtının biçimini de kaydeder.
- Portföy, Her sonucun nasıl oluştuğu…: son karşılaştırmadaki her gereksinim için sonuca hangi adımların götürdüğünü gösterir.
- Portföy, Karşılaştırmanın tamamını yinele: artık her gereksinimi yapay zekâya yeniden sorar. Şimdiye kadar değişmeyen gereksinimler önceki yapay zekâ yanıtını koruduğu için yineleme aynı sonuçları gösteriyordu. Aynısı yapay zekâ ile yeniden gruplama için de geçerlidir. Elle verilen sonuçlar yine korunur.
- Ayarlar, Yapay zekâya gönderilen istekler: son 50 istek için gönderilen metnin yanında yapay zekânın yanıtı da gösterilir.

## 0.97.0
- Portfolio, comparison: requirements are now matched with capabilities that have another name in the product. A project speaks of "assembly areas", the product of "shapes on the map": until now only capabilities with similar words were compared, so such matches were missed. The AI now first goes through the list of everything the products can do and selects the likely capabilities, then assesses them in full as before.
- Portfolio, existing results: what is missing or only partly in the product is checked once more against this list, with about 60 requirements per AI request. Select Compare to start it. All other results are retained.
- Portfolio, Terms…: explain names from Jira in general words, for a project or for a product and all projects that use it. Requirements with a new or changed term are compared again. The terms are the glossary of the project knowledge.
- Portfolio, In use: the number of requirements that use the capabilities is shown next to it, also per capability group and per capability, and in Excel. A capability counts once, even if many requirements use it.

### Türkçe
- Portföy, karşılaştırma: gereksinimler artık üründe başka bir adı olan yeteneklerle de eşleştirilir. Proje "toplanma bölgesi" derken ürün "haritadaki şekiller" der: şimdiye kadar yalnızca benzer sözcükler içeren yetenekler karşılaştırıldığı için bu eşleşmeler bulunamıyordu. Yapay zekâ artık önce ürünlerin tüm yeteneklerinin listesini inceleyip olası olanları seçer, ardından bunları önceki gibi ayrıntılı değerlendirir.
- Portföy, mevcut sonuçlar: üründe olmayan veya kısmen olan gereksinimler bu listeyle bir kez daha kontrol edilir; bir yapay zekâ isteğinde yaklaşık 60 gereksinim bulunur. Başlatmak için Karşılaştır'ı seçin. Diğer tüm sonuçlar korunur.
- Portföy, Terimler…: Jira'daki adları genel sözcüklerle açıklayın; bir proje için ya da bir ürün ve onu kullanan tüm projeler için. Yeni veya değişen terim içeren gereksinimler yeniden karşılaştırılır. Terimler, proje bilgisindeki sözlüktür.
- Portföy, Kullanılan: yetenekleri kullanan gereksinimlerin sayısı yanında, ayrıca yetenek grubu ve yetenek başına ve Excel'de gösterilir. Bir yetenek, birçok gereksinim kullansa da bir kez sayılır.

## 0.96.1
- Group with AI: groups are created whichever way the model names them, for example "2. Routing" or "**Routing**" instead of "Routing". Until now one difference in the name left every capability without a group, although the app reported that it had finished.
- Group with AI: when no capability could be assigned, the app says that grouping failed and why, and keeps the groups there were before.
- Portfolio: when a comparison or grouping ended while another page was open, the pages now show its result. Until now they said "finished" and still showed the earlier figures, for example "In use".
- Portfolio: starting a task while another one is running now shows a clear message instead of "Conflict".

### Türkçe
- Yapay zekâ ile gruplama: model grupları nasıl adlandırırsa adlandırsın gruplar oluşturulur, örneğin "Routing" yerine "2. Routing" veya "**Routing**". Şimdiye kadar adda tek bir fark olduğunda uygulama bittiğini bildirdiği hâlde hiçbir yetenek bir gruba girmiyordu.
- Yapay zekâ ile gruplama: hiçbir yetenek atanamadığında uygulama gruplamanın başarısız olduğunu ve nedenini söyler, önceki grupları da korur.
- Portföy: bir karşılaştırma veya gruplama başka bir sayfa açıkken bittiğinde sayfalar artık onun sonucunu gösterir. Şimdiye kadar "bitti" yazıyor ama önceki değerleri, örneğin "Kullanılan" sayısını göstermeye devam ediyordu.
- Portföy: bir işlem çalışırken başka bir işlem başlatıldığında artık "Conflict" yerine anlaşılır bir ileti gösterilir.

## 0.96.0
- Statuses and versions: a new section in Settings defines how the app reads your Jira where statuses and versions do not show the actual state. It shows the result next to the current one before you save. Nothing is changed in Jira, and without a choice everything is read as before.
- Closed NCRs and bugs: as Jira says, or by the statuses you select, for example Resolved. Resolved NCRs then no longer count as open on Home, in the Portfolio, the releases, the test executions and the sprints.
- Finished releases: as Jira says, or by release date. Single versions of a project can be set by hand, so that old versions are no longer shown as overdue.
- Version order: by release date, by version number (2.10 is newer than 2.9), or in your own order per project. It decides what is only in a later version.
- Cancelled issues: by the usual words, or by the statuses and resolutions you select. Cancelled stories are left out of the Portfolio.
- Portfolio, key points: the Overview points out projects with NCRs and bugs that may be closed although Jira does not say so, and releases long past their date that are not released in Jira.

### Türkçe
- Durumlar ve sürümler: Ayarlar'daki yeni bölüm, durumlar ve sürümler gerçek durumu göstermediğinde uygulamanın Jira'yı nasıl okuyacağını belirler. Kaydetmeden önce sonucu şu anki değerin yanında gösterir. Jira'da hiçbir şey değişmez; seçim yapılmazsa her şey önceki gibi okunur.
- Kapatılan NCR'ler ve hatalar: Jira'ya göre veya seçtiğiniz durumlara göre, örneğin Resolved. Böylece çözülmüş NCR'ler Ana sayfa'da, Portföy'de, sürümlerde, test koşumlarında ve sprintlerde artık açık sayılmaz.
- Tamamlanan sürümler: Jira'ya göre veya yayın tarihine göre. Bir projenin sürümleri tek tek de belirlenebilir; böylece eski sürümler artık gecikmiş görünmez.
- Sürüm sırası: yayın tarihine göre, sürüm numarasına göre (2.10, 2.9'dan yenidir) veya proje için belirlediğiniz sıraya göre. Neyin yalnızca sonraki sürümde olduğunu bu sıra belirler.
- İptal edilen kayıtlar: yaygın sözcüklere göre veya seçtiğiniz durum ve çözümlere göre. İptal edilen hikâyeler Portföy'e dahil edilmez.
- Portföy, öne çıkanlar: Genel bakış, Jira'ya göre açık görünen ama muhtemelen kapatılmış NCR ve hataları olan projeleri ve tarihi çoktan geçmiş ancak Jira'da yayınlanmamış sürümleri gösterir.

## 0.95.0
- Portfolio, when a product capability is available: Products → Availability… defines which stories count as finished: as Jira says (as before), by the statuses you select, by the fix versions you select, or always. It applies to all products, and single products can differ. The dialog shows the number of stories per choice and the result before it is saved. No new comparison and no AI requests are needed, and nothing is changed in Jira.
- Portfolio, reason for low figures: the product capabilities in use now state why the others are not, for example 0 of 40 · 25 matched but not finished. The Overview points out products whose stories may be finished although Jira does not say so.
- Portfolio, two results instead of Not in this version yet: Not finished in the product, and Only in a later version than the one the project uses.
- Portfolio, deltas: the selected statuses also decide when a delta counts as implemented.
- Installation: new versions are published for Windows only. The app can still be built from the source on other systems.

### Türkçe
- Portföy, bir ürün yeteneğinin ne zaman kullanılabilir olduğu: Ürünler → Kullanılabilirlik ölçütü… hangi hikâyelerin tamamlanmış sayılacağını belirler: Jira'ya göre (önceki gibi), seçtiğiniz durumlara göre, seçtiğiniz düzeltme sürümlerine göre veya her zaman. Tüm ürünler için geçerlidir, tek tek ürünler için farklı olabilir. Pencere, her seçeneğin yanında hikâye sayısını ve kaydetmeden önce sonucu gösterir. Yeni karşılaştırma ve yapay zekâ isteği gerekmez, Jira'da hiçbir şey değişmez.
- Portföy, düşük değerlerin nedeni: kullanılan ürün yetenekleri artık diğerlerinin neden kullanılmadığını belirtir; örneğin 0/40, 25 tanesi eşleşti, ancak tamamlanmadı. Genel bakış, Jira'ya göre tamamlanmamış görünen ama muhtemelen tamamlanmış hikâyeleri olan ürünleri gösterir.
- Portföy, Bu sürümde henüz yok yerine iki sonuç: Üründe tamamlanmadı ve projenin kullandığından Yalnızca sonraki sürümde.
- Portföy, farklar: seçilen durumlar bir farkın ne zaman gerçekleştirilmiş sayılacağını da belirler.
- Kurulum: yeni sürümler yalnızca Windows için yayımlanır. Uygulama diğer sistemlerde kaynak koddan derlenebilir.

## 0.94.0
- Portfolio, page per requirement: select a requirement to see why it has its result, with the text of the product that shows it, the capabilities, all tests with their results, NCRs and bugs, and similar requirements of other projects.
- Portfolio, Draft tests: creates test drafts for deltas and for requirements without a test. The AI uses the requirement, the delta and the steps of the product's tests, and tests only what the products do not show. The drafts are saved under Tests → Drafts; nothing is created in Jira.
- Portfolio, similar requirements: Developed in several projects and Similar projects no longer group requirements that only share common words, for example Customer can see their invoices and Customer can update their address.
- AI answers: when tests are drafted, the priority is chosen from fixed values. Small AI models could write endless text there.

### Türkçe
- Portföy, gereksinim sayfası: bir gereksinimi seçtiğinizde sonucunun nedenini, bunu gösteren ürün metnini, yetenekleri, sonuçlarıyla tüm testleri, NCR'leri ve hataları ve diğer projelerdeki benzer gereksinimleri görürsünüz.
- Portföy, Test taslağı oluştur: farklar ve testi olmayan gereksinimler için test taslakları hazırlar. Yapay zekâ gereksinimi, farkı ve ürün testlerinin adımlarını kullanır ve yalnızca ürünlerin göstermediği kısmı test eder. Taslaklar Testler → Taslaklar altına kaydedilir; Jira'da hiçbir şey oluşturulmaz.
- Portföy, benzer gereksinimler: Birden fazla projede geliştirilenler ve Benzer projeler, yalnızca ortak sözcükler içeren gereksinimleri artık gruplamaz; örneğin müşterinin faturalarını görmesi ile adresini değiştirmesi.
- Yapay zekâ yanıtları: test taslaklarında öncelik artık sabit değerlerden seçilir. Küçük yapay zekâ modelleri bu alana sonu gelmeyen metinler yazabiliyordu.

## 0.93.0
- Portfolio, comparison: far fewer requests to the AI. Each requirement is now assessed once with the best candidates of all products in use, instead of once per product, and the requirements of all projects share the requests. In a test with 14 products and 34 projects, a first comparison took 202 instead of 902 requests, with a quarter of the text.
- Portfolio, updates: a new or changed product story is compared only with the requirements it resembles. Previously, every requirement without a match was sent again. A product story that was changed and now provides a missing requirement is also noticed.
- Portfolio, more accurate matches: the AI has to quote the text of the product before it gives a result, the best candidates are found also without an embedding model, and a better limit than required no longer counts as a delta. Standard sentences that appear in many stories are ignored.
- Portfolio, figures per product: a requirement that one product provides is no longer counted as missing for the other products. A requirement that no product provides is counted for the product it belongs to.
- Portfolio, cancelled stories: stories, NCRs and bugs that were cancelled, rejected or closed as a duplicate in Jira are ignored.
- Portfolio, Compare: the menu shows about how many AI requests a comparison takes. Existing results are kept; to renew them, select Repeat the full comparison once.
- Portfolio, product versions: functions that the version in use does not have yet are no longer counted as in use and no longer selected in the test scope; they are listed under After a product update. When you change the version of a product under Products and relations, tests that passed before are shown as To be repeated.
- Portfolio, status limits: the limits for At risk and Watch can be changed (How the status is decided → Change the limits…). An open NCR or bug of the highest severity now also means At risk. Projects of equal status are sorted by the nearest release.
- Portfolio, releases: an overdue release stays visible next to the following one and is shown in red.
- Portfolio, colors: green and red are now used only for test results. Blue shades show what the products provide, orange shows what is not in the product.
- Portfolio, corrected figures: Similar projects counted finished stories as Tested successfully, failed tests and open deltas had different meanings on different pages, and requests that differ only in a value were counted as conflicts.
- Portfolio, shorter pages: the Overview no longer repeats the lists of products, projects and families. Requested by projects is now part of Project requests; select a product there to see all requests to it. The project selection on the left is hidden in the Portfolio.

### Türkçe
- Portföy, karşılaştırma: yapay zekâya çok daha az istek gönderilir. Her gereksinim artık her ürün için ayrı ayrı değil, kullanılan tüm ürünlerin en iyi adaylarıyla birlikte tek seferde değerlendirilir; tüm projelerin gereksinimleri istekleri paylaşır. 14 ürün ve 34 projeyle yapılan bir testte ilk karşılaştırma 902 yerine 202 istek aldı ve gönderilen metin dörtte birine indi.
- Portföy, güncellemeler: yeni veya değişen bir ürün hikâyesi yalnızca benzediği gereksinimlerle karşılaştırılır. Önceden eşleşmesi olmayan her gereksinim yeniden gönderiliyordu. Değiştirilen ve artık eksik bir gereksinimi karşılayan ürün hikâyeleri de fark edilir.
- Portföy, daha doğru eşleşmeler: yapay zekâ sonuç vermeden önce ürünün metnini alıntılamak zorundadır, en iyi adaylar gömme modeli olmadan da bulunur ve istenenden daha iyi bir sınır değer artık fark sayılmaz. Birçok hikâyede geçen standart cümleler dikkate alınmaz.
- Portföy, ürün bazındaki sayılar: bir ürünün karşıladığı gereksinim artık diğer ürünlerde eksik sayılmaz. Hiçbir ürünün karşılamadığı gereksinim, ait olduğu ürün için sayılır.
- Portföy, iptal edilen hikâyeler: Jira'da iptal edilen, reddedilen veya mükerrer olarak kapatılan hikâyeler, NCR'ler ve hatalar dikkate alınmaz.
- Portföy, Karşılaştır: menü, bir karşılaştırmanın yaklaşık kaç yapay zekâ isteği gerektirdiğini gösterir. Mevcut sonuçlar korunur; yenilemek için bir kez Karşılaştırmanın tamamını yinele seçeneğini kullanın.
- Portföy, ürün sürümleri: kullanılan sürümde henüz bulunmayan işlevler artık kullanılıyor sayılmaz ve test kapsamında seçilmez; Ürün güncellemesinden sonra başlığı altında listelenir. Ürünler ve ilişkiler altında bir ürünün sürümünü değiştirdiğinizde, daha önce geçen testler Yinelenmeli olarak gösterilir.
- Portföy, durum sınırları: Riskte ve İzlenmeli sınırları değiştirilebilir (Durum nasıl belirlenir → Sınırları değiştir…). En yüksek önem derecesinde açık bir NCR veya hata olan projeler de artık Riskte sayılır. Aynı durumdaki projeler en yakın sürüme göre sıralanır.
- Portföy, sürümler: gecikmiş bir sürüm, sonraki sürümün yanında kırmızı olarak görünmeye devam eder.
- Portföy, renkler: yeşil ve kırmızı artık yalnızca test sonuçları için kullanılır. Mavi tonları ürünlerin sağladıklarını, turuncu üründe olmayanları gösterir.
- Portföy, düzeltilen sayılar: Benzer projeler bitmiş hikâyeleri başarıyla test edilmiş sayıyordu, başarısız testler ve açık farklar sayfalara göre farklı anlamlar taşıyordu, yalnızca değeri farklı olan talepler çelişki sayılıyordu.
- Portföy, daha kısa sayfalar: Genel bakış artık ürün, proje ve aile listelerini tekrarlamaz. Projelerin talepleri artık Proje talepleri sayfasındadır; bir ürüne yönelik tüm talepleri görmek için orada ürünü seçin. Soldaki proje seçimi Portföy'de gizlenir.

## 0.92.0
- Portfolio, conflicting requests: Products → Project requests shows where projects request different things of the same capability of a product, for example two different limits. The app states whether one solution that meets the strictest request is sufficient, or whether the product needs a setting or a variant. If a result is wrong, select No conflict. Run Compare once after the update.
- Portfolio, developed in several projects: the same page lists requirements that two or more projects develop separately because no product provides them. They can be added to the missing stories of a product. Both lists are also available as Excel.
- Portfolio, customers: Projects → Customers shows all projects of a customer together, with status, open deltas, tests, next release, the products in use with their open problems, and conflicting requests.
- Portfolio, similar projects: the page of a project lists other projects with corresponding requirements. Select one to compare the requirements and solutions, and to put its tests into a test execution of your project.
- Portfolio, test effort: the page of a project, the page of a customer and the status report show an estimate of the test effort left. The minutes per test can be changed under Test scope.

### Türkçe
- Portföy, çelişen talepler: Ürünler → Proje talepleri, projelerin bir ürünün aynı yeteneği için farklı şeyler talep ettiği yerleri gösterir; örneğin iki farklı sınır değer. Uygulama, en sıkı talebi karşılayan tek bir çözümün yeterli olup olmadığını veya ürün için bir ayar ya da varyant gerekip gerekmediğini belirtir. Sonuç yanlışsa Çelişki yok seçeneğini kullanın. Güncellemeden sonra bir kez Karşılaştır'ı çalıştırın.
- Portföy, birden fazla projede geliştirilenler: aynı sayfa, hiçbir ürün karşılamadığı için iki veya daha fazla projenin ayrı ayrı geliştirdiği gereksinimleri listeler. Bunlar bir ürünün eksik hikâyelerine eklenebilir. Her iki liste Excel olarak da indirilebilir.
- Portföy, müşteriler: Projeler → Müşteriler, bir müşterinin tüm projelerini birlikte gösterir: durum, açık farklar, testler, sonraki sürüm, açık sorunlarıyla kullanılan ürünler ve çelişen talepler.
- Portföy, benzer projeler: bir projenin sayfası, gereksinimleri örtüşen diğer projeleri listeler. Birini seçerek gereksinimleri ve çözümleri karşılaştırabilir, testlerini kendi projenizin test koşumuna ekleyebilirsiniz.
- Portföy, test eforu: proje sayfası, müşteri sayfası ve durum raporu kalan test eforunun tahminini gösterir. Test başına dakika değerleri Test kapsamı bölümünde değiştirilebilir.

## 0.91.0
- Portfolio, trend: Test status now shows how stories with a test, successful tests and open NCRs have changed since last month, over 3 months or over a year, in total and by product and project. The page of a project shows its own changes. The app records these figures each time the Portfolio is read, so the first comparison is available the day after the update.
- Portfolio, baselines: save how a project stands at a milestone, for example contract, PDR or CDR (Projects → select a project → Baselines). Later the page shows which requirements, results, deltas, tests and product versions have changed since, also as Excel. Nothing is written to Jira.
- Portfolio, status report: can be limited to one customer, family, product or project, on the page, as Markdown and as Excel. The report also states what has changed since last month.
- Portfolio, nightly update: the Portfolio is read from Jira every night while the app is open. In Settings → Automatic analysis you can also have new and changed requirements compared by the AI, or turn the update off.

### Türkçe
- Portföy, eğilim: Test durumu sayfası artık testi olan hikâyelerin, başarılı testlerin ve açık NCR'lerin son bir ayda, üç ayda veya bir yılda nasıl değiştiğini toplam olarak ve ürün ile proje bazında gösterir. Her projenin sayfasında kendi değişiklikleri yer alır. Uygulama bu değerleri Portföy her okunduğunda kaydeder; ilk karşılaştırma güncellemeden bir gün sonra görüntülenebilir.
- Portföy, referans noktaları: bir projenin sözleşme, PDR veya CDR gibi bir kilometre taşındaki durumunu kaydedin (Projeler → bir proje seçin → Referans noktaları). Sayfa daha sonra hangi gereksinimlerin, sonuçların, farkların, testlerin ve ürün sürümlerinin değiştiğini gösterir; Excel olarak da indirilebilir. Jira'ya hiçbir şey yazılmaz.
- Portföy, durum raporu: sayfada, Markdown'da ve Excel'de tek bir müşteri, aile, ürün veya proje ile sınırlandırılabilir. Rapor son bir aydaki değişiklikleri de belirtir.
- Portföy, gece güncellemesi: uygulama açıkken Portföy her gece Jira'dan okunur. Ayarlar → Otomatik analiz bölümünde yeni ve değişen gereksinimlerin yapay zekâ ile karşılaştırılmasını da seçebilir veya güncellemeyi kapatabilirsiniz.

## 0.90.0
- Test results: every page now uses the last result of a test, wherever it was run. The app compares its own reading with the status that Xray shows, so results from older executions and from other Jira projects are included. Requires Xray on Data Center or Server.
- Test results: your own result statuses in Xray, such as "PASSED WITH REMARKS", now count as passed or failed, as they are mapped in the Xray settings. Until now, they counted as neither. Blocked and aborted runs no longer count as failed on some pages.
- Releases and Release sign-off: each test counts once, with its last result. Until now, a test that passed its retest still counted as failed in Releases, and Release sign-off used the newest execution instead of the last run.
- Releases and Release sign-off: the tests of the release's test plans are included. Plan tests that are in no execution are listed as not run, and executions of these plans without a version count as well.
- Releases and Release sign-off: a story with a test that was linked after the last analysis no longer appears as a story without tests. Up to 3000 issues of a release are read instead of 1000, with a note if there are more.
- Release sign-off: open critical NCRs are included in the tile for critical bugs, as in the exit criteria.
- Portfolio: a test that is linked with a requirement counts wherever it was run, also in an execution of the product. For projects that are one part of a Jira project, the test figures include only their own tests.
- Sprint: tests of other Jira projects now have a result.
- NCR verification: shows the last result of each verification test. When checking whether a problem was reported again, all bugs of the project are considered, whatever their issue type is called.
- Conformance matrix: a clause is shown as passed only when all of its tests have passed. Until now, a blocked test was sufficient.
- Health checks: blocked runs no longer make a test "Flaky" or "Repeatedly failing". For tests that were not run recently, the last result known to Xray is shown.
- Test runs: the pass rate is calculated in the same way on all pages: passed tests of all tests that have a result. A failed test that has passed a later run is no longer listed as failing.

### Türkçe
- Test sonuçları: her sayfa artık bir testin nerede çalıştırıldığına bakmadan son sonucunu kullanır. Uygulama kendi okuduğunu Xray'in gösterdiği durumla karşılaştırır; böylece eski koşumlardaki ve başka Jira projelerindeki sonuçlar da dahil edilir. Xray Data Center veya Server gerekir.
- Test sonuçları: Xray'de tanımladığınız "PASSED WITH REMARKS" gibi kendi sonuç durumlarınız artık Xray ayarlarındaki eşlemeye göre başarılı veya başarısız sayılır. Şimdiye kadar ikisi de sayılmıyordu. Engellenen ve durdurulan koşumlar artık bazı sayfalarda başarısız sayılmaz.
- Sürümler ve Sürüm onayı: her test bir kez, son sonucuyla sayılır. Şimdiye kadar tekrar testini geçen bir test Sürümler sayfasında hâlâ başarısız sayılıyor, Sürüm onayı ise son çalıştırma yerine en yeni koşumu kullanıyordu.
- Sürümler ve Sürüm onayı: sürümün test planlarındaki testler dahil edilir. Hiçbir koşumda bulunmayan plan testleri koşulmamış olarak listelenir; bu planların sürüm bilgisi olmayan koşumları da sayılır.
- Sürümler ve Sürüm onayı: son analizden sonra testi bağlanan bir hikâye artık testsiz hikâye olarak görünmez. Bir sürümün 1000 yerine 3000 kaydına kadar okunur; daha fazlası varsa belirtilir.
- Sürüm onayı: açık kritik NCR'ler, çıkış kriterlerinde olduğu gibi kritik hatalar kutusuna da dahildir.
- Portföy: bir gereksinime bağlı test, nerede çalıştırıldığına bakılmaksızın sayılır; ürünün koşumlarındaki sonuçlar da buna dahildir. Bir Jira projesinin yalnızca bir parçası olan projelerde test rakamları yalnızca kendi testlerini içerir.
- Sprint: başka Jira projelerindeki testlerin de artık sonucu vardır.
- NCR doğrulama: her doğrulama testinin son sonucunu gösterir. Bir sorunun yeniden bildirilip bildirilmediği kontrol edilirken, kayıt türünün adı ne olursa olsun projenin tüm hataları dikkate alınır.
- Uygunluk matrisi: bir madde ancak tüm testleri geçtiğinde başarılı gösterilir. Şimdiye kadar engellenmiş bir test yeterli oluyordu.
- Sağlık kontrolleri: engellenen koşumlar artık bir testi "Kararsız" veya "Sürekli başarısız" yapmaz. Yakın zamanda koşulmayan testlerde Xray'in bildiği son sonuç gösterilir.
- Test koşumları: başarı oranı tüm sayfalarda aynı şekilde hesaplanır: sonucu olan tüm testler içinde başarılı olanlar. Sonraki bir koşumda geçen başarısız bir test artık başarısız olarak listelenmez.

## 0.89.0
- Tests of other Jira projects: a test that is linked with a story, for example by "tested by", now counts wherever it is. Until now, tests were read only from the project of the story, so the story appeared to have no test. This applies to Coverage, Traceability, Regression and the Portfolio, including the results of these tests.
- Test results: when a test was run in several executions, the result of the last run counts. Until now, it was the result of the execution that was edited last, so an old failure could reappear.
- Portfolio, wording: the result of a requirement now reads "In the product", "Partly in the product" or "Not in the product" instead of "Covered" or "Not covered", because it says whether a product provides the requirement and not whether it is tested. Tests are shown in their own column, "Tests in this project".
- Portfolio, tests: failed tests are listed with their execution. A failed product test no longer marks a requirement as failed when the project's own tests for it have passed.
- Portfolio, comparison: the AI must now quote the text of the product that shows a match, and the app verifies the quotation. Doubtful matches are assessed a second time, more strictly; without evidence they are marked "To be checked". The quotation is shown with the result. "Reject the match" removes a wrong one. The first comparison after this update checks all earlier matches again.
- Portfolio, comparison: a capability whose story in the product is neither done nor released no longer counts as provided. The requirement is marked "Not in this version yet".
- Portfolio, comparison: a requirement for which the AI returned no result is shown as "To be checked", with the capabilities that have a similar text or a link in Jira. It no longer counts as provided. Confirm or change it, also for several requirements at once, or repeat the comparison.
- Portfolio, comparison: when several products each provide a part of a requirement, the AI also assesses whether they provide it together. The project needs a test of its own for this combination.
- Portfolio, deltas: each delta has a status. Open: not implemented yet. Implemented: the story of the project is done in Jira. Tested: all tests of the project for it have passed, and the delta is closed. "Open deltas" counts only those that are not closed.
- Portfolio, deltas: each delta has a type: function, limit, interface, data or environment. The summary of a project shows the deltas by type, and the list can be filtered by type and status. The next comparison determines the types of existing deltas.
- Portfolio, Requested by projects: shows the type of each request and whether the project has already implemented it.
- Excel and status report: new columns for the type and status of a delta, open deltas and results to be checked.
- Fixed: an open ⋯ menu stayed open in the wrong place when the size of the window changed.

### Türkçe
- Başka Jira projelerindeki testler: bir hikâyeye örneğin "tested by" ile bağlı bir test, artık hangi projede olursa olsun sayılır. Şimdiye kadar testler yalnızca hikâyenin projesinden okunuyor, hikâye testsiz görünüyordu. Bu, Kapsam, İzlenebilirlik, Regresyon ve Portföy için, testlerin sonuçları dahil geçerlidir.
- Test sonuçları: bir test birden fazla koşumda çalıştırıldıysa son çalıştırmanın sonucu geçerlidir. Şimdiye kadar en son düzenlenen koşumun sonucu alınıyor, eski bir başarısızlık yeniden görünebiliyordu.
- Portföy, ifadeler: bir gereksinimin sonucu artık "Kapsanmış" veya "Kapsanmamış" yerine "Üründe var", "Üründe kısmen var" veya "Üründe yok" olarak gösterilir; çünkü sonuç, gereksinimin test edilip edilmediğini değil, bir ürünün onu karşılayıp karşılamadığını belirtir. Testler "Bu projedeki testler" adlı ayrı bir sütundadır.
- Portföy, testler: başarısız testler koşumlarıyla birlikte listelenir. Projenin kendi testleri başarılıysa başarısız bir ürün testi gereksinimi artık başarısız olarak işaretlemez.
- Portföy, karşılaştırma: yapay zekâ artık eşleşmeyi gösteren ürün metnini alıntılamak zorundadır ve uygulama alıntıyı doğrular. Şüpheli eşleşmeler ikinci kez, daha sıkı değerlendirilir; kanıt yoksa "Kontrol edilmeli" olarak işaretlenir. Alıntı, sonuçla birlikte gösterilir. "Eşleşmeyi reddet" yanlış bir eşleşmeyi kaldırır. Bu güncellemeden sonraki ilk karşılaştırma önceki tüm eşleşmeleri yeniden kontrol eder.
- Portföy, karşılaştırma: üründeki hikâyesi tamamlanmamış ve yayımlanmamış bir yetenek artık karşılanmış sayılmaz. Gereksinim "Bu sürümde henüz yok" olarak işaretlenir.
- Portföy, karşılaştırma: yapay zekânın sonuç vermediği gereksinimler, metni benzer olan veya Jira'da bağlantısı bulunan yeteneklerle birlikte "Kontrol edilmeli" olarak gösterilir ve artık karşılanmış sayılmaz. Tek tek veya topluca onaylayabilir, değiştirebilir ya da karşılaştırmayı yineleyebilirsiniz.
- Portföy, karşılaştırma: birden fazla ürün bir gereksinimin birer kısmını karşılıyorsa yapay zekâ, birlikte tamamını karşılayıp karşılamadıklarını da değerlendirir. Bu birleşim için projenin kendi testi gerekir.
- Portföy, farklar: her farkın bir durumu vardır. Açık: henüz gerçekleştirilmedi. Gerçekleştirildi: projenin hikâyesi Jira'da tamamlandı. Test edildi: projenin buna ait tüm testleri geçti ve fark kapandı. "Açık farklar" yalnızca kapanmamış olanları sayar.
- Portföy, farklar: her farkın bir türü vardır: işlev, sınır değer, arayüz, veri veya ortam. Proje özeti farkları türüne göre gösterir; liste, türe ve duruma göre filtrelenebilir. Mevcut farkların türü bir sonraki karşılaştırmada belirlenir.
- Portföy, Projelerin talepleri: her talebin türünü ve projenin bunu daha önce gerçekleştirip gerçekleştirmediğini gösterir.
- Excel ve durum raporu: farkın türü ve durumu, açık farklar ve kontrol edilmesi gereken sonuçlar için yeni sütunlar.
- Düzeltildi: pencere boyutu değiştiğinde açık ⋯ menüsü yanlış yerde açık kalıyordu.

## 0.88.0
- Portfolio: four tabs instead of six. Families is now a view of Projects, and Impact a view of Products.
- Portfolio, Projects: one table for all projects, with status, coverage, open deltas, test results, open NCRs and bugs, and the next release. It can be filtered by status. Projects without relations to products are listed as well.
- Portfolio, status: the status no longer requires an AI analysis. It is derived from the stories, tests, test runs and NCRs in Jira. A few open NCRs or failed tests are mentioned, but no longer put every project on "Watch".
- Portfolio, Test status: the summary counts products and projects separately and shows names instead of project keys.
- Portfolio, requirements of a project: these are now the stories in Jira by default. Requirements of imported specifications are used only if you select them on the page of the project, or as long as the project has no stories.
- Portfolio, tests: a requirement or capability counts as tested successfully only when all of its tests have passed. A delta requires a test of the project itself.
- Portfolio, Releases: one line per release, grouped by date, with the details on request.
- Releases: NCRs, bugs, epics and sub-tasks are no longer counted as stories without a test. Open NCRs of a release are shown together with its open bugs.
- Portfolio, Team & test runs: more compact, with 20 entries per group and the rest on request.
- Status report: products and projects are listed separately and by name.

### Türkçe
- Portföy: altı yerine dört sekme. Aileler artık Projeler sekmesinin, Etki ise Ürünler sekmesinin bir görünümü.
- Portföy, Projeler: tüm projeler için tek tablo: durum, kapsam, açık farklar, test sonuçları, açık NCR ve hatalar ve bir sonraki sürüm. Duruma göre filtrelenebilir. Ürünlerle ilişkisi olmayan projeler de listelenir.
- Portföy, durum: durum için artık yapay zekâ analizi gerekmez. Jira'daki hikâyelerden, testlerden, test koşumlarından ve NCR'lerden belirlenir. Birkaç açık NCR veya başarısız test belirtilir, ancak artık her projeyi "İzlenmeli" durumuna getirmez.
- Portföy, Test durumu: özet, ürünleri ve projeleri ayrı sayar ve proje anahtarları yerine adları gösterir.
- Portföy, projenin gereksinimleri: varsayılan olarak artık Jira'daki hikâyelerdir. İçe aktarılan şartnamelerin gereksinimleri yalnızca projenin sayfasında seçerseniz veya projenin henüz hikâyesi yoksa kullanılır.
- Portföy, testler: bir gereksinim veya yetenek, ancak tüm testleri geçtiğinde başarıyla test edilmiş sayılır. Bir fark için projenin kendi testi gerekir.
- Portföy, Sürümler: sürüm başına bir satır, tarihe göre gruplanmış; ayrıntılar istendiğinde açılır.
- Sürümler: NCR'ler, hatalar, epic'ler ve alt görevler artık testi olmayan hikâye sayılmaz. Bir sürümün açık NCR'leri açık hatalarıyla birlikte gösterilir.
- Portföy, Ekip ve test koşumları: daha derli toplu; grup başına 20 kayıt gösterilir, kalanı istendiğinde açılır.
- Durum raporu: ürünler ve projeler ayrı ayrı ve adlarıyla listelenir.

## 0.87.0
- Portfolio, Overview: shows the general picture first: five figures, the key points by product, project and family, the map, and one table each for products and projects. Single issues are no longer listed there.
- Portfolio, products: each product shows its capability groups with how much of them projects use, how far they are tested, and how many projects its open problems affect.
- Portfolio, Projects (previously "Requirements and deltas"): compares all projects by coverage, delta and test results, sorted or grouped by family or customer. A project opens with a summary by product and area; the single requirements are one step further.
- Portfolio, Families: opens with a comparison of all families, then a summary per family: what the variants have in common in each area.
- Portfolio, Impact: summarizes the open problems by product or by project. "Details" lists the capabilities with their issues.
- Portfolio, Test status: "Needs your attention" has one line per subject with the projects concerned, and the status report starts with a summary that does not list test executions. "With test executions" shows the previous form.
- Status report: releases past their date are counted as overdue; they were counted among the releases of the next 14 days.

### Türkçe
- Portföy, Genel bakış: önce genel resmi gösterir: beş temel sayı, ürün, proje ve aile bazında öne çıkanlar, harita ve ürünler ile projeler için birer tablo. Tek tek kayıtlar artık burada listelenmez.
- Portföy, ürünler: her ürün, yetenek gruplarıyla birlikte bunların ne kadarının projelerce kullanıldığını, ne ölçüde test edildiğini ve açık sorunlarının kaç projeyi etkilediğini gösterir.
- Portföy, Projeler (önceki adı "Gereksinimler ve farklar"): tüm projeleri kapsama, fark ve test sonuçlarına göre karşılaştırır; sıralanabilir, aileye veya müşteriye göre gruplanabilir. Bir proje, ürün ve alan bazında özetiyle açılır; tek tek gereksinimler bir adım sonradadır.
- Portföy, Aileler: tüm ailelerin karşılaştırmasıyla açılır; ardından her aile için özet gelir: varyantların her alanda ortak olan yönleri.
- Portföy, Etki: açık sorunları ürüne veya projeye göre özetler. "Ayrıntılar", yetenekleri kayıtlarıyla listeler.
- Portföy, Test durumu: "İlgilenmeniz gerekenler" her konu için ilgili projelerle tek satır gösterir; durum raporu, test koşumlarını listelemeyen bir özetle başlar. "Test koşumlarıyla" önceki biçimi gösterir.
- Durum raporu: tarihi geçen sürümler artık gecikmiş olarak sayılır; önceden önümüzdeki 14 günün sürümleri arasında sayılıyordu.

## 0.86.1
- Adding approved tests to Jira, sending results to Xray: if you opened another project while this was running, the remaining tests or results were not written. They now go to the project they were started for, with the chosen fix version.
- Adding approved tests to Jira: a draft that is rejected or edited while others are being created is no longer written in its earlier state.
- Specifications and standards: Excel files that are actually web pages, XML or text can be read, for example the export "Excel (HTML)" of Jira and the exports of older requirements tools.
- A double click on a button, or a second click while the first one is still being processed, sends the request only once. Approving drafts and pinning a project now report an error instead of doing nothing visible.
- Regression set, CSV: titles that begin like a formula are shown as text in Excel.

### Türkçe
- Onaylanan testleri Jira'ya ekleme, sonuçları Xray'e gönderme: işlem sürerken başka bir proje açarsanız kalan testler veya sonuçlar yazılmıyordu. Artık işlemin başlatıldığı projeye ve seçilen düzeltme sürümüyle yazılırlar.
- Onaylanan testleri Jira'ya ekleme: diğerleri oluşturulurken reddedilen veya düzenlenen bir taslak artık önceki hâliyle yazılmaz.
- Şartnameler ve standartlar: aslında web sayfası, XML veya metin olan Excel dosyaları okunabilir; örneğin Jira'nın "Excel (HTML)" dışa aktarımı ve eski gereksinim araçlarının dışa aktarımları.
- Bir düğmeye çift tıklamak veya ilk tıklama işlenirken yeniden tıklamak isteği yalnızca bir kez gönderir. Taslakları onaylama ve proje sabitleme, hata olduğunda artık bunu bildirir; önceden görünür bir şey olmuyordu.
- Regresyon seti, CSV: formül gibi başlayan başlıklar Excel'de metin olarak gösterilir.

## 0.86.0
- Portfolio, map of products and projects: redesigned, also for dozens of products and projects. Products are on the left, projects on the right, and the width of a line shows how much of the project the product covers.
- Portfolio, map, selection: select a product or project to highlight everything it is connected to, also through other products, with the coverage per product and the key figures. "Only these" reduces the map to these entries.
- Portfolio, map, grouping: the variants of a family or the projects of a customer are kept together and can be shown as one entry. The map can be shown in the whole window, and the choice between map and matrix is remembered.
- Projects: if you chose another project while Coverage, Drafts or Project knowledge was still loading, the page could show the data of the previous project. This no longer happens.
- Error messages: a page that cannot be loaded, for example Drafts or Settings, now says why and offers another try. It remained empty before.
- Portfolio: in a small window, the list "To review" was wider than the window. A project whose name is not known is now shown with its key.
- Turkish interface: the remaining test runs per person and the notes about the test set issue type were not translated.

### Türkçe
- Portföy, ürün ve proje haritası: onlarca ürün ve proje için de uygun olacak şekilde yeniden tasarlandı. Ürünler solda, projeler sağdadır; çizginin kalınlığı, ürünün projenin ne kadarını kapsadığını gösterir.
- Portföy, harita, seçim: bir ürün veya proje seçtiğinizde, diğer ürünler üzerinden olanlar dahil tüm bağlantıları, ürün bazında kapsama ve temel sayılarla birlikte vurgulanır. "Yalnızca bunlar" haritayı bu öğelere indirger.
- Portföy, harita, gruplama: bir ailenin varyantları veya bir müşterinin projeleri bir arada tutulur ve tek öğe olarak gösterilebilir. Harita tüm pencerede gösterilebilir; harita veya matris seçimi hatırlanır.
- Projeler: Kapsam, Taslaklar veya Proje bilgisi yüklenirken başka bir proje seçerseniz sayfa önceki projenin verilerini gösterebiliyordu. Bu artık olmuyor.
- Hata mesajları: yüklenemeyen bir sayfa, örneğin Taslaklar veya Ayarlar, artık nedenini belirtir ve yeniden deneme olanağı sunar. Önceden boş kalıyordu.
- Portföy: küçük bir pencerede "İncelenecek" listesi pencereden genişti. Adı bilinmeyen bir proje artık anahtarıyla gösterilir.
- Türkçe arayüz: kişi başına kalan test koşumları ve test seti kayıt türüyle ilgili notlar çevrilmemişti.

## 0.85.0
- Portfolio, Capability groups: the page "Capabilities" shows the capability groups of all products, for example Routing, Map layers and Offline maps of a map application, against the projects that use them. Each cell shows how many capabilities of a group a project uses; select it to list them. Each group also shows its tests, failed tests and open NCRs and bugs.
- Portfolio, Group with AI: the groups are the components or epics in Jira. Where these do not provide a meaningful structure, the AI groups the capabilities of a product by function. You can rename, merge and add groups and move capabilities. The groups are stored in the app only; Jira remains unchanged.
- Portfolio, Requirements and deltas: the card of each product shows which of its capability groups the project uses.
- Portfolio, Excel: the capability groups and the projects that use them can be exported.
- Turkish interface: some progress texts, such as "Reading stories and tests from Jira", were translated only partly.

### Türkçe
- Portföy, Yetenek grupları: "Yetenekler" sayfası, tüm ürünlerin yetenek gruplarını (örneğin bir harita uygulamasının Rota, Harita katmanları ve Çevrimdışı haritalar gruplarını) bunları kullanan projelerle karşılaştırmalı gösterir. Her hücre, bir projenin gruptaki kaç yeteneği kullandığını gösterir; listelemek için hücreyi seçin. Her grup için testler, başarısız testler, açık NCR'ler ve hatalar da gösterilir.
- Portföy, Yapay zekâ ile grupla: gruplar Jira'daki bileşenler veya epic'lerdir. Bunlar anlamlı bir yapı oluşturmuyorsa yapay zekâ bir ürünün yeteneklerini işlevlerine göre gruplar. Grupları yeniden adlandırabilir, birleştirebilir, ekleyebilir ve yetenekleri taşıyabilirsiniz. Gruplar yalnızca uygulamada saklanır; Jira değişmez.
- Portföy, Gereksinimler ve farklar: her ürünün kartı, projenin ürünün hangi yetenek gruplarını kullandığını gösterir.
- Portföy, Excel: yetenek grupları ve bunları kullanan projeler dışa aktarılabilir.
- Türkçe arayüz: "Hikâyeler ve testler Jira'dan okunuyor" gibi bazı ilerleme metinleri yalnızca kısmen çevriliyordu.

## 0.84.0
- Portfolio, dozens of products and projects: the pages are now designed for large numbers. The Overview shows a matrix of projects and products with the share of covered requirements in each cell, sorted by name or by lowest coverage. The map remains available for a selection, and a search by name, key, customer or family limits matrix, map and table together. Long lists show the most important entries first.
- Portfolio, Products and relations: search and filter the list, and set the type, customer, family or a used product for all rows shown at once. The products in use, with their versions, are now entered directly in the row of the project. Suggested relations can be added all at once.
- Portfolio, Impact: filters by reason (NCR, bug, failed test, change, fix not in use), product and project. Capabilities used by many projects show the first projects and the rest on request.
- Portfolio, Capabilities: with many projects, the names of the projects and capabilities stay visible while you scroll.
- Portfolio, speed: several projects are read from Jira at the same time, and several relations are compared at the same time. Before a large comparison, the app says how many requests it sends to the AI. A cancelled comparison continues where it stopped.
- Choose projects: tick any number of projects, or all that match a search; the page is updated once, when you select Done.

### Türkçe
- Portföy, onlarca ürün ve proje: sayfalar artık büyük sayılar için tasarlandı. Genel bakış, projeleri ve ürünleri her hücrede kapsanan gereksinimlerin oranıyla gösteren bir matris içerir; ada veya en düşük kapsamaya göre sıralanır. Harita bir seçim için kullanılmaya devam eder; ad, anahtar, müşteri veya aile araması matrisi, haritayı ve tabloyu birlikte daraltır. Uzun listeler önce en önemli kayıtları gösterir.
- Portföy, Ürünler ve ilişkiler: listede arama ve filtreleme yapın; türü, müşteriyi, aileyi veya kullanılan bir ürünü gösterilen tüm satırlar için tek seferde belirleyin. Kullanılan ürünler ve sürümleri artık doğrudan projenin satırında girilir. Önerilen ilişkiler tek seferde eklenebilir.
- Portföy, Etki: nedene (NCR, hata, başarısız test, değişiklik, kullanılmayan düzeltme), ürüne ve projeye göre filtreler. Birçok projenin kullandığı yetenekler önce ilk projeleri, istendiğinde kalanları gösterir.
- Portföy, Yetenekler: çok sayıda projede, kaydırırken proje ve yetenek adları görünür kalır.
- Portföy, hız: birkaç proje Jira'dan aynı anda okunur, birkaç ilişki aynı anda karşılaştırılır. Büyük bir karşılaştırmadan önce uygulama, yapay zekâya kaç istek göndereceğini belirtir. İptal edilen bir karşılaştırma kaldığı yerden devam eder.
- Projeleri seçin: istediğiniz sayıda projeyi veya bir aramayla eşleşenlerin tümünü işaretleyin; sayfa, Bitti'yi seçtiğinizde bir kez güncellenir.

## 0.83.0
- Portfolio, new structure: the portfolio now focuses on products and projects instead of due dates. Products are developed in-house for reuse, projects are delivered to customers. The Overview shows a map of what is based on what, how far the products cover the requirements of the projects, and what to review.
- Portfolio, Products and relations: classify each Jira project, enter the customer, and specify which project uses which product in which version. Relations are suggested from the links in Jira, and one Jira project can be divided by components.
- Portfolio, Requirements and deltas: each requirement of a project is compared with the capabilities of the products it uses. The result is covered, in a later version, partly covered with the delta, not covered or project-specific, and can be set manually. The Test scope lists which product tests to run again in the project, which deltas require additional tests, and what requires complete tests, and creates the test execution.
- Portfolio, Capabilities: shows which project uses which capability of a product, unused and untested capabilities, and what several projects request from the product.
- Portfolio, Families: compares the variants of a product or project, such as web and desktop editions, side by side: common capabilities, differences, and reusable tests of the other variants.
- Portfolio, Impact: enter a story, test, NCR or bug to see the affected requirements, projects, customers and variants, also through other products, and create a test execution for the retests.
- Portfolio, Test status: projects, team, releases and the status report are now on this page. The status report has a new section on products and projects, and the new pages can be exported to Excel.

### Türkçe
- Portföy, yeni yapı: portföy artık son tarihler yerine ürünlere ve projelere odaklanıyor. Ürünler yeniden kullanılmak üzere kurum içinde geliştirilir, projeler müşterilere teslim edilir. Genel bakış; neyin neye dayandığını gösteren haritayı, ürünlerin proje gereksinimlerini ne ölçüde kapsadığını ve incelenecekleri gösterir.
- Portföy, Ürünler ve ilişkiler: her Jira projesini sınıflandırın, müşterisini girin ve hangi projenin hangi ürünün hangi sürümünü kullandığını belirtin. İlişkiler Jira'daki bağlantılardan önerilir; bir Jira projesi bileşenlere göre bölünebilir.
- Portföy, Gereksinimler ve farklar: bir projenin her gereksinimi, kullandığı ürünlerin yetenekleriyle karşılaştırılır. Sonuç kapsanıyor, sonraki bir sürümde, farkıyla birlikte kısmen kapsanıyor, kapsanmıyor veya projeye özgü olur ve elle de belirlenebilir. Test kapsamı; projede yeniden koşulacak ürün testlerini, ek test gerektiren farkları ve eksiksiz test gerektirenleri listeler ve test koşumunu oluşturur.
- Portföy, Yetenekler: hangi projenin bir ürünün hangi yeteneğini kullandığını, kullanılmayan ve test edilmeyen yetenekleri ve birden fazla projenin üründen taleplerini gösterir.
- Portföy, Aileler: bir ürünün veya projenin web ve masaüstü sürümleri gibi varyantlarını yan yana karşılaştırır: ortak yetenekler, farklar ve diğer varyantların yeniden kullanılabilir testleri.
- Portföy, Etki: etkilenen gereksinimleri, projeleri, müşterileri ve varyantları başka ürünler üzerinden olanlar dahil görmek için bir hikâye, test, NCR veya hata girin ve tekrar testleri için bir test koşumu oluşturun.
- Portföy, Test durumu: projeler, ekip, sürümler ve durum raporu artık bu sayfada. Durum raporunda ürünler ve projeler için yeni bir bölüm var; yeni sayfalar Excel'e aktarılabilir.

## 0.82.1
- Specifications, Excel: files whose rows clearly say shall, must or should are no longer refused with "no requirements found". A sheet with columns such as No, Description and Version was taken for a list of revisions; sheets with a Type column, an uncommon name for the requirement column or a legend above the table were affected too. The rows themselves now decide, whatever the columns are named.
- Specifications, messages: when a file cannot be used, the reason is shown on the page in plain words and stays until you close it. Encrypted files, for example with a password or a sensitivity label, are recognized, and a sheet that cannot be read is listed under what was left out.

### Türkçe
- Şartnameler, Excel: satırlarında açıkça shall, must, should veya -malıdır geçen dosyalar artık "gereksinim bulunamadı" denilerek reddedilmiyor. No, Description ve Version gibi sütunları olan bir sayfa revizyon listesi sanılıyordu; Type sütunu olan, gereksinim sütununun adı alışılmadık olan veya tablonun üstünde açıklama bulunan sayfalar da etkileniyordu. Artık sütun adları ne olursa olsun satırların kendisi belirleyicidir.
- Şartnameler, iletiler: bir dosya kullanılamadığında nedeni sayfada sade bir dille gösterilir ve siz kapatana kadar kalır. Parola veya gizlilik etiketiyle şifrelenmiş dosyalar tanınır; okunamayan sayfalar belgeden alınmayanlar arasında listelenir.

## 0.82.0
- New Year theme: from 15 December to 6 January the app has falling snow, a string of lights and a small winter landscape, in the light and the dark theme. The snow stays behind the cards, so texts remain easy to read. The ❄ button beside the theme button switches it off and on, and your choice is remembered. If your system is set to reduce motion, nothing moves.

### Türkçe
- Yılbaşı teması: 15 Aralık - 6 Ocak arasında uygulamada yağan kar, ışık zinciri ve küçük bir kış manzarası bulunur; açık ve koyu temada çalışır. Kar, kartların arkasında kalır, böylece metinler rahatça okunur. Tema düğmesinin yanındaki ❄ düğmesi temayı kapatır ve açar; seçiminiz hatırlanır. Sisteminizde hareketi azaltma ayarı açıksa hiçbir şey hareket etmez.

## 0.81.1
- Standards, test methods: when a standard describes how its own requirements are tested, for example in an annex with test procedures or an abstract test suite, these tests are now used. Each clause gets the test of the standard with its conditions, steps and assessment, and the AI starts from it.
- Requirements written as commands ("Enforce …", "Review …"), as in catalogs of security controls, are now recognized as mandatory. Discussions, guidance and references below them are not taken for rules, and control enhancements such as AC-2(1) are clauses of their own.
- Reading documents: names and editions of European standards (EN 303 645, V2.1.1), titles in a frame on the cover, requirements in a framed table and lists after a colon are read correctly.
- Tried with 9 more published standards from security, accessibility, broadcasting and software safety. To use this for a standard you imported earlier, read its document again and design the tests again.

### Türkçe
- Standartlar, test yöntemleri: bir standart kendi gereksinimlerinin nasıl test edileceğini anlatıyorsa (örneğin test yordamları içeren bir ek veya soyut test paketi), bu testler artık kullanılır. Her madde, standardın testini koşulları, adımları ve değerlendirmesiyle alır; yapay zekâ da buradan başlar.
- Güvenlik kontrolü kataloglarında olduğu gibi komut biçiminde yazılan gereksinimler ("Enforce …", "Review …") artık zorunlu olarak tanınır. Altlarındaki açıklama, kılavuz ve kaynaklar kural sayılmaz; AC-2(1) gibi kontrol geliştirmeleri ayrı madde olur.
- Belge okuma: Avrupa standartlarının adları ve sürümleri (EN 303 645, V2.1.1), kapakta çerçeve içindeki başlıklar, çerçeveli tablodaki gereksinimler ve iki noktadan sonraki listeler doğru okunur.
- Güvenlik, erişilebilirlik, yayıncılık ve yazılım emniyeti alanlarından yayımlanmış 9 standartla daha denendi. Daha önce içe aktardığınız bir standartta kullanmak için belgesini yeniden okuyun ve testleri yeniden tasarlayın.

## 0.81.0
- Standards, tests for the standard as a whole: test design no longer looks at single clauses only. The app reads the purpose, scope, general rules and conformance of a standard and adds tests that go across its clauses, for example end-to-end use, consistency and error handling. "Tests for the standard as a whole" in Test design switches them on or off.
- About this standard: Test design shows what the standard is for, whom it applies to, which rules hold everywhere, and which aspects are tested across clauses. "Read and design again…" repeats only this part.
- Without AI you get tests that every part that applies is implemented, that the general rules hold in every part, that an item keeps its content on its whole way, that values of one message work together, and that all requirements of a claimed level are met.
- More complete tests for clauses: the AI now gets the clause above, the clauses and tables it refers to, and the general rules of the standard. Rules beside a limit or inside a table get tests too. Mandatory rules without a test are asked for once more, and what is still missing is named at the end.
- Clauses that only describe something, without "shall" or "should", are no longer skipped.
- Conformance: a new group "The standard as a whole" with its tests and results, also in the Excel file.
- Reading documents: bookmarks of a PDF are used for chapters, watermarks and running heads are removed, requirements in frames and conformance levels (A, AA, Level 2) are recognized, and binding words in capitals (MUST, SHOULD) are respected.
- More file types: web pages (.html), Markdown and plain text, internet standards (RFC) as text, and requirement lists in Excel or CSV. Tried with 19 published standards from different fields.

### Türkçe
- Standartlar, standardın bütünü için testler: test tasarımı artık yalnızca tek tek maddelere bakmaz. Uygulama standardın amacını, kapsamını, genel kurallarını ve uygunluk koşullarını okur; uçtan uca kullanım, tutarlılık ve hata durumları gibi maddeler arası testler ekler. Test tasarımındaki "Standardın bütünü için testler" seçeneğiyle açıp kapatabilirsiniz.
- Bu standart hakkında: Test tasarımı, standardın amacını, neleri kapsadığını, her yerde geçerli kuralları ve maddeler arasında test edilen konuları gösterir. "Yeniden oku ve tasarla…" yalnızca bu bölümü yineler.
- Yapay zekâ olmadan da testler oluşur: geçerli her bölümün karşılandığı, genel kuralların her bölümde geçerli olduğu, bir öğenin tüm yol boyunca içeriğini koruduğu, bir mesajın değerlerinin birlikte çalıştığı ve beyan edilen seviyenin tüm gereksinimlerinin karşılandığı denetlenir.
- Maddeler için daha eksiksiz testler: yapay zekâ artık üst maddeyi, atıf yapılan maddeleri ve tabloları, ayrıca standardın genel kurallarını da görür. Bir sınırın yanındaki veya tablo içindeki kurallar için de test oluşur. Testi olmayan zorunlu kurallar bir kez daha istenir; hâlâ eksik kalanlar sonunda belirtilir.
- Yalnızca açıklama içeren, "shall" veya "should" geçmeyen maddeler artık atlanmaz.
- Uygunluk: testleri ve sonuçlarıyla birlikte yeni "Standardın bütünü" grubu; Excel dosyasında da yer alır.
- Belge okuma: bölümler için PDF yer imleri kullanılır, filigranlar ve sayfa başlıkları ayıklanır, çerçeveli gereksinimler ve uygunluk seviyeleri (A, AA, Level 2) tanınır, büyük harfle yazılan bağlayıcı sözcükler (MUST, SHOULD) dikkate alınır.
- Daha fazla dosya türü: web sayfaları (.html), Markdown ve düz metin, metin biçimindeki internet standartları (RFC) ve Excel veya CSV gereksinim listeleri. Farklı alanlardan yayımlanmış 19 standartla denendi.

## 0.80.2
- Standards: removing a standard now also deletes its test drafts. You decide in the dialog, and drafts that were edited, approved or rejected are only deleted when you choose it. Tests in Jira are not changed.
- Test drafts of standards you removed earlier: the Drafts tab shows how many there are, and you can delete them together or keep them.

### Türkçe
- Standartlar: bir standart kaldırıldığında test taslakları da silinir. Buna pencerede siz karar verirsiniz; düzenlenmiş, onaylanmış veya reddedilmiş taslaklar yalnızca siz seçerseniz silinir. Jira'daki testler değişmez.
- Daha önce kaldırdığınız standartların test taslakları: Taslaklar sekmesi sayısını gösterir; hepsini birlikte silebilir veya tutabilirsiniz.

## 0.80.1
- Questions from the assistant: the suggested answers were missing with some AI models. The app now reads them in the forms models use, and asks for them again when a question comes without any. Click "Ask again" once under Project knowledge to get them for your open questions.

### Türkçe
- Asistanın soruları: bazı yapay zekâ modellerinde önerilen cevaplar görünmüyordu. Uygulama artık bunları modellerin kullandığı farklı biçimlerde okur ve cevap önerisi olmayan sorular için yeniden ister. Açık sorularınızda görmek için Proje bilgisi altında bir kez "Yeniden sor" düğmesine tıklayın.

## 0.80.0
- Model per task: under Settings → AI server you can choose a model of its own for analysis, drafts and short checks, for example a large one for the analysis and a fast one for drafts.
- Backup model: a second model answers while the usual one is not available, has used up its quota or is busy for more than a minute. The app says when this happened.
- AI usage (Settings): requests, tokens, time and failures per day, by feature, model or project, with a CSV export. Counting starts with this version.
- Compare two models (Settings → AI server): both analyze a few of your own stories, and you see the answers, the time and the tokens side by side. Nothing changes in the app or in Jira.
- Faster start: the app remembers for 14 days which kind of requests your AI server accepts, instead of finding it out again after every start.
- "Test AI connection" checks every model you have selected.

### Türkçe
- İşe göre model: Ayarlar → Yapay zekâ sunucusu altında analiz, taslaklar ve kısa denetimler için ayrı birer model seçebilirsiniz; örneğin analiz için büyük, taslaklar için hızlı bir model.
- Yedek model: asıl model kullanılamadığında, kotası dolduğunda veya bir dakikadan uzun süre meşgul olduğunda ikinci bir model yanıt verir. Uygulama bunu belirtir.
- Yapay zekâ kullanımı (Ayarlar): gün başına istek, token, süre ve başarısız istekler; özelliğe, modele veya projeye göre, CSV olarak dışa aktarılabilir. Sayım bu sürümle başlar.
- İki modeli karşılaştır (Ayarlar → Yapay zekâ sunucusu): iki model kendi hikâyelerinizden birkaçını analiz eder; yanıtları, süreyi ve token sayısını yan yana görürsünüz. Uygulamada ve Jira'da hiçbir şey değişmez.
- Daha hızlı başlangıç: uygulama, yapay zekâ sunucunuzun hangi tür istekleri kabul ettiğini her açılışta yeniden denemek yerine 14 gün boyunca hatırlar.
- "Yapay zekâ bağlantısını test et", seçtiğiniz her modeli dener.

## 0.79.0
- Acceptance criteria: the coverage report now shows for each criterion of a story whether it is covered, partly covered or not covered, and by which test. This also works when the criteria are part of the description.
- Coverage score: it is now calculated from these criteria, so you can see where a score comes from. A story without criteria is judged by the behaviours its text states.
- Test drafts name the acceptance criteria they check.
- Exports: the coverage report (Markdown) and the traceability matrix (Excel, new sheet "Acceptance criteria") contain the criteria with their tests.
- Thinking level: under Settings → AI server you can set how long the model thinks, separately for analysis, drafts and short checks. "Low" makes drafts of bugs, NCRs and tests faster if your model supports it.
- Safety: texts in Jira that give instructions to an AI ("ignore the previous instructions…") are not to be followed, and the app names the issues that contain them.
- After this update the next analysis reads all stories once again.

### Türkçe
- Kabul kriterleri: kapsam raporu artık bir hikâyenin her kriteri için kapsanıp kapsanmadığını veya kısmen kapsandığını ve bunu hangi testin yaptığını gösterir. Kriterler açıklamanın içinde olduğunda da çalışır.
- Kapsam puanı: artık bu kriterlerden hesaplanır; böylece puanın nereden geldiğini görebilirsiniz. Kriteri olmayan bir hikâye, metninde belirtilen davranışlara göre değerlendirilir.
- Test taslakları, denetledikleri kabul kriterlerini belirtir.
- Dışa aktarma: kapsam raporu (Markdown) ve izlenebilirlik matrisi (Excel, yeni "Acceptance criteria" sayfası) kriterleri testleriyle birlikte içerir.
- Düşünme düzeyi: Ayarlar → Yapay zekâ sunucusu altında modelin ne kadar düşüneceğini analiz, taslaklar ve kısa denetimler için ayrı ayrı belirleyebilirsiniz. Modeliniz destekliyorsa "Düşük", hata, NCR ve test taslaklarını hızlandırır.
- Güvenlik: Jira'daki yapay zekâya yönelik talimatlara ("önceki talimatları yok say…") uyulmaması istenir ve uygulama bunları içeren kayıtları belirtir.
- Bu güncellemeden sonraki ilk analiz tüm hikâyeleri bir kez daha okur.

## 0.78.0
- Waiting for the AI: a line shows how long a request has been running and whether the AI server is busy. Stop ends the request, and so does closing the dialog.
- Cancel: cancelling an analysis or another job now also ends the requests that are running, instead of waiting for their answers.
- Content filters: a text that the filter of your AI gateway refuses no longer stops the other stories. Only that story is left out, and the app names it.
- Quota: if the quota or budget of the AI gateway is used up, the app says so at once instead of trying again for 30 minutes. If the gateway names a time, the app shows it.
- Turkish texts: they are no longer shortened more than necessary. The app now learns from the AI server how long a text may be.
- Connections: if a proxy closes long requests, the app reads the answer piece by piece, which keeps the connection open.
- Embeddings: long texts and servers that accept only a few texts per request no longer make the similarity search fail.
- Error messages of the AI server now say what is wrong and what to do, for example that the model is unknown or the API key has no access.
- AI settings: "Extra request fields" now also work with the Anthropic format, and the model list also works with older gateways.

### Türkçe
- Yapay zekâyı beklerken: bir satır, isteğin ne kadar süredir çalıştığını ve yapay zekâ sunucusunun meşgul olup olmadığını gösterir. "Durdur" isteği sonlandırır; pencereyi kapatmak da aynı işi görür.
- İptal: bir analizi veya başka bir işi iptal etmek artık çalışan istekleri de sonlandırır, yanıtları beklenmez.
- İçerik filtreleri: yapay zekâ ağ geçidinizin filtresinin reddettiği bir metin artık diğer hikâyeleri durdurmaz. Yalnızca o hikâye dışarıda kalır ve uygulama onu belirtir.
- Kota: yapay zekâ ağ geçidinin kotası veya bütçesi dolduysa uygulama 30 dakika boyunca yeniden denemek yerine bunu hemen bildirir. Ağ geçidi bir süre belirtirse uygulama bunu gösterir.
- Türkçe metinler: artık gereğinden fazla kısaltılmaz. Uygulama, bir metnin ne kadar uzun olabileceğini yapay zekâ sunucusundan öğrenir.
- Bağlantılar: bir proxy uzun istekleri kapatıyorsa uygulama yanıtı parça parça okur, böylece bağlantı açık kalır.
- Gömmeler: uzun metinler ve istek başına az sayıda metin kabul eden sunucular artık benzerlik aramasını başarısız kılmaz.
- Yapay zekâ sunucusunun hata mesajları artık neyin yanlış olduğunu ve ne yapılacağını söyler; örneğin modelin tanınmadığını veya API anahtarının erişimi olmadığını.
- Yapay zekâ ayarları: "Ek istek alanları" artık Anthropic biçiminde de çalışır; model listesi eski ağ geçitlerinde de alınır.

## 0.77.0
- Test steps: the analysis, the field review and the search for missing stories now read the steps Xray stores for a test. Before, the AI saw only its title and description.
- Long texts: stories are sent to the AI up to 30,000 characters (3,000 before), acceptance criteria up to 15,000, and tests in full in most cases. If something still has to be shortened, the app names the stories.
- Test data: suggested tests now come with the values to use in each step.
- Passwords: more ways of writing passwords, tokens and keys are recognized and masked, also in tables, JSON and Turkish texts. They are put back into the AI's answer, so a draft no longer shows [HIDDEN].
- Safety: a text in which a placeholder such as [HIDDEN] is left is not written to Jira. The app asks for the real value instead.
- Feedback on drafts: a password in a draft no longer damages the other fields.
- Answers: words such as "customer 1" are no longer mistaken for a masked name, and an answer that breaks off halfway is requested again instead of being used.
- After this update the next analysis reads all stories once again, as the AI now gets more information.

### Türkçe
- Test adımları: analiz, alan incelemesi ve eksik hikâye araması artık Xray'in bir test için sakladığı adımları da okur. Önceden yapay zekâ yalnızca başlığı ve açıklamayı görüyordu.
- Uzun metinler: hikâyeler yapay zekâya 30.000 karaktere kadar (önceden 3.000), kabul kriterleri 15.000 karaktere kadar, testler ise çoğu durumda tam olarak gönderilir. Yine de kısaltma gerekirse uygulama ilgili hikâyeleri belirtir.
- Test verisi: önerilen testler artık her adımda kullanılacak değerlerle gelir.
- Parolalar: parola, token ve anahtarların daha fazla yazım biçimi tanınır ve gizlenir; tablolarda, JSON içinde ve Türkçe metinlerde de. Yapay zekânın yanıtına geri konurlar, böylece taslaklarda artık [HIDDEN] görünmez.
- Güvenlik: içinde [HIDDEN] gibi bir yer tutucu kalan metin Jira'ya yazılmaz. Uygulama bunun yerine gerçek değeri ister.
- Taslaklara geri bildirim: taslaktaki bir parola artık diğer alanları bozmaz.
- Yanıtlar: "müşteri 1" gibi sözler artık gizlenmiş bir adla karıştırılmaz; yarıda kesilen bir yanıt kullanılmaz, yeniden istenir.
- Bu güncellemeden sonraki ilk analiz tüm hikâyeleri bir kez yeniden okur, çünkü yapay zekâ artık daha fazla bilgi alır.

## 0.76.0
- Status of NCRs: "Mark verified" can now also change the status of the NCR in Jira. The app offers the changes your workflow allows and asks for the fields they require. "Change status…" does the same for NCRs that are already verified.
- Test plans: a new test execution can be put into an Xray test plan. Tests that the plan does not contain yet are added to it.
- Outdated tests: "Update…" proposes new steps for a test whose story changed. You check and edit them, and the app writes them to the existing test in Jira.
- Story comments: decisions in the comments of a story are now used in the analysis. Can be turned off under Settings → Jira.
- Access token: the app reminds you from 14 days before your Jira token expires.
- Links: "Link again…" on a created test makes the links that Jira refused earlier.
- Reports without the AI: "Write it yourself" fills in a bug or NCR from the test and your description, for example while the AI server is down.
- Undo: status changes and changed test steps can be undone under Jira changes.

### Türkçe
- NCR durumu: "Doğrulandı olarak işaretle" artık NCR'ın Jira'daki durumunu da değiştirebilir. Uygulama, iş akışınızın izin verdiği değişiklikleri sunar ve bunların gerektirdiği alanları sorar. "Durumu değiştir…" aynı işlemi önceden doğrulanmış NCR'lar için yapar.
- Test planları: yeni bir test koşumu Xray test planına eklenebilir. Planda henüz bulunmayan testler de plana eklenir.
- Güncelliğini yitiren testler: "Güncelle…", hikâyesi değişen bir test için yeni adımlar önerir. Adımları kontrol edip düzenlersiniz, uygulama da bunları Jira'daki mevcut teste yazar.
- Hikâye yorumları: hikâyelerin yorumlarındaki kararlar artık analizde kullanılır. Ayarlar → Jira bölümünden kapatılabilir.
- Erişim anahtarı: uygulama, Jira anahtarınızın süresi dolmadan 14 gün önce hatırlatmaya başlar.
- Bağlantılar: oluşturulmuş bir testteki "Yeniden bağla…", Jira'nın daha önce reddettiği bağlantıları kurar.
- Yapay zekâsız raporlar: "Kendim yazacağım", bir hatayı veya NCR'ı testten ve açıklamanızdan doldurur; örneğin yapay zekâ sunucusu çalışmadığında.
- Geri alma: durum değişiklikleri ve değiştirilen test adımları Jira değişiklikleri sayfasından geri alınabilir.

## 0.75.0
- Required fields: when your Jira requires a field that the app cannot fill in, for example "Team", the approval dialog now asks for it. The value is remembered for the next issues of the project and can be changed each time. This applies to tests, stories, epics, bugs, NCRs, test sets and test executions.
- Faster creation of tests: steps, components, assignee and preconditions now go to Jira together with the new test. Five tests take about 18 requests instead of 36, and links are created in parallel.
- Check Jira: a new button under Settings → Jira shows the Jira version, your permissions, the issue types and fields the app found, how priorities are matched, and the required fields with their values. It only reads.

### Türkçe
- Zorunlu alanlar: Jira, uygulamanın dolduramadığı bir alanı (örneğin "Ekip") zorunlu tutuyorsa onay penceresi artık bu alanı sorar. Değer, projenin sonraki kayıtları için saklanır ve her seferinde değiştirilebilir. Bu; testler, hikâyeler, epic'ler, hatalar, NCR'ler, test setleri ve test koşumları için geçerlidir.
- Daha hızlı test oluşturma: adımlar, bileşenler, atanan kişi ve ön koşullar artık yeni testle birlikte Jira'ya gönderilir. Beş test için 36 yerine yaklaşık 18 istek yapılır ve bağlantılar paralel oluşturulur.
- Jira kontrolü: Ayarlar → Jira altındaki yeni düğme; Jira sürümünü, yetkilerinizi, uygulamanın bulduğu kayıt türlerini ve alanları, önceliklerin nasıl eşleştiğini ve zorunlu alanları değerleriyle gösterir. Yalnızca okur.

## 0.74.0
- Fixed: when Jira answered that it is busy just after creating an issue, the issue was created twice. The app now checks whether it exists before trying again.
- Fixed: new issues get a priority also where the priorities have other names, for example Blocker, Critical, Major and Minor. A priority that cannot be set is reported.
- Fixed: when Xray failed while writing the steps of a new test, the test kept only the first steps. They are now removed again, and the complete list stays in the description.
- Fixed: new issues are also created when labels or other fields are not on Jira's create screen. The app sets these fields afterwards, or says which ones could not be set.
- Fixed: where several fields are named "Severity", the severity is now read from the one that is filled in, and written to the one used in the project.
- Fixed: epics are also recognised when the field "Epic Link" was renamed or translated.
- Fixed: a single lost answer or broken connection no longer ends a long analysis. The app reads that part again.
- Fixed: issues that were moved to another project are found by their old key.
- Fixed: the burndown shows the actual dates of long test executions, sprints are read from all boards, and removing a test from a test set without Xray keeps the other links between the two issues.

### Türkçe
- Düzeltildi: Jira bir kaydı oluşturduktan hemen sonra meşgul olduğunu bildirirse kayıt iki kez oluşturuluyordu. Uygulama artık yeniden denemeden önce kaydın var olup olmadığını kontrol eder.
- Düzeltildi: Önceliklerin adı farklı olsa da (örneğin Blocker, Critical, Major ve Minor) yeni kayıtlara öncelik atanır. Atanamayan öncelik bildirilir.
- Düzeltildi: Xray yeni bir testin adımlarını yazarken hata verirse testte yalnızca ilk adımlar kalıyordu. Artık bunlar geri alınır ve listenin tamamı açıklamada kalır.
- Düzeltildi: Etiketler veya başka alanlar Jira'nın oluşturma ekranında olmasa da yeni kayıtlar oluşturulur. Uygulama bu alanları sonradan doldurur ya da hangilerinin doldurulamadığını söyler.
- Düzeltildi: "Severity" adlı birden fazla alan varsa önem derecesi artık dolu olan alandan okunur ve projede kullanılan alana yazılır.
- Düzeltildi: "Epic Link" alanının adı değiştirilmiş veya çevrilmiş olsa da epic'ler tanınır.
- Düzeltildi: Tek bir kayıp yanıt veya kopan bağlantı artık uzun bir analizi sonlandırmaz. Uygulama o bölümü yeniden okur.
- Düzeltildi: Başka bir projeye taşınan kayıtlar eski anahtarlarıyla bulunur.
- Düzeltildi: Burndown, uzun test koşumlarının gerçek tarihlerini gösterir; sprintler tüm panolardan okunur; Xray olmadan bir testi test setinden çıkarmak iki kayıt arasındaki diğer bağlantıları korur.

## 0.73.0
- Error messages: when Jira or Confluence cannot be read, the app says what is wrong and what to do, for example that the access token has expired. Web pages and technical texts are no longer shown.
- Error messages: a button next to the message opens the right part of Settings.
- Setup: the address of any Jira page can be pasted. The app shortens it to the start address.
- Setup: the connection test tells a wrong token, a wrong address, a sign-in page, a CAPTCHA, a certificate that is not trusted and a missing network connection apart. It answers within seconds when Jira is down.
- Fixed: with an expired token the app started with "No report yet". It now opens as usual, with the reason and the stored data.
- Fixed: Regression set and Sign-off said that the project has no versions when Jira could not be read, also after a new token was entered.

### Türkçe
- Hata mesajları: Jira veya Confluence okunamadığında uygulama, sorunun ne olduğunu ve ne yapılacağını söyler; örneğin erişim token'ının süresinin dolduğunu. Web sayfaları ve teknik metinler artık gösterilmez.
- Hata mesajları: Mesajın yanındaki düğme, Ayarlar'ın ilgili bölümünü açar.
- Kurulum: Herhangi bir Jira sayfasının adresi yapıştırılabilir. Uygulama bunu başlangıç adresine kısaltır.
- Kurulum: Bağlantı testi; yanlış token, yanlış adres, oturum açma sayfası, CAPTCHA, güvenilmeyen sertifika ve ağ bağlantısı sorununu birbirinden ayırır. Jira kapalıyken saniyeler içinde yanıt verir.
- Düzeltildi: Token'ın süresi dolduğunda uygulama "Henüz rapor yok" ile açılıyordu. Artık her zamanki gibi, nedeni ve kayıtlı verileri göstererek açılır.
- Düzeltildi: Jira okunamadığında Regresyon seti ve Onay, projenin sürümü olmadığını söylüyordu; yeni bir token girildikten sonra da.

## 0.72.0
- Issue links: a new section in Settings describes which issue types are linked how, for example "NCR is created by Test Execution". The rules are shown as a diagram, and the app can suggest them from the links in a project.
- Issue links: new tests, bugs and NCRs are linked as the rules say. An NCR from a failed test can be linked to its test execution as well.
- Coverage: the new page Links lists issues whose required link is missing or differs from the rules. Links can be added or replaced there after your approval.
- Test executions: NCRs and bugs linked to the execution itself are shown. For each test, open ones are listed first.
- Release sign-off: open bugs and NCRs linked to a test execution of the release are now counted.

### Türkçe
- Kayıt bağlantıları: Ayarlar'daki yeni bölüm, hangi kayıt türlerinin nasıl bağlandığını tanımlar; örneğin "NCR is created by Test Execution". Kurallar bir şemada gösterilir ve uygulama bunları bir projedeki bağlantılardan önerebilir.
- Kayıt bağlantıları: Yeni testler, hatalar ve NCR'ler kurallara göre bağlanır. Başarısız bir testten açılan NCR, test koşumuna da bağlanabilir.
- Kapsam: Yeni Bağlantılar sayfası, zorunlu bağlantısı eksik olan veya kurallardan farklı bağlanan kayıtları listeler. Bağlantılar burada onayınızla eklenebilir veya değiştirilebilir.
- Test koşumları: Doğrudan koşuma bağlı NCR'ler ve hatalar gösterilir. Her testte açık olanlar önce listelenir.
- Sürüm onayı: Sürümün test koşumlarına bağlı açık hatalar ve NCR'ler artık sayılır.

## 0.71.0
- Standards: a new page under Stories for documents the product must comply with, such as MIL-STD or STANAG. PDF, Word and Excel files are read with chapters, clauses, code tables, figures and page numbers.
- Standards: select the chapters that apply and design tests for them. Tables, limits, conditions and procedures become tests by fixed rules without AI, written rules with AI. Every test names its clause and page.
- Standards: the conformance matrix shows the latest result of each clause, also as Excel. Two editions can be compared, and scope and tests taken over.
- Standards: the text sent to the AI is set for each document: all, released chapters or nothing. Documents with a marking such as RESTRICTED are locked until someone permits it.
- Standards: clauses that apply to a story, bug or NCR are given to the AI when it drafts.
- Drafts: a test can have a table of cases. It is shown in the draft, in Jira, in Excel and in Gherkin.
- Fixed: the ⋯ menus, for example on a requirement, were cut off by the table around them.

### Türkçe
- Standartlar: Ürünün uyması gereken MIL-STD veya STANAG gibi belgeler için Hikâyeler altında yeni bir sayfa. PDF, Word ve Excel dosyaları; bölümleri, maddeleri, kod tabloları, şekilleri ve sayfa numaralarıyla okunur.
- Standartlar: Geçerli bölümleri seçin ve bunlar için test tasarlayın. Tablolar, sınırlar, koşullar ve yordamlar yapay zekâ olmadan sabit kurallarla, yazılı kurallar yapay zekâ ile teste dönüştürülür. Her test, maddesini ve sayfasını belirtir.
- Standartlar: Uygunluk matrisi her maddenin son sonucunu gösterir ve Excel olarak alınabilir. İki sürüm karşılaştırılabilir, kapsam ve testler devralınabilir.
- Standartlar: Yapay zekâya gönderilen metin her belge için ayarlanır: tümü, gönderime açılan bölümler veya hiçbiri. RESTRICTED gibi bir işaret taşıyan belgeler, izin verilene kadar kilitlidir.
- Standartlar: Bir hikâye, hata veya NCR için geçerli maddeler, taslak hazırlanırken yapay zekâya verilir.
- Taslaklar: Bir testin durum tablosu olabilir. Tablo taslakta, Jira'da, Excel'de ve Gherkin'de gösterilir.
- Düzeltildi: ⋯ menüleri, örneğin bir gereksinimde, çevresindeki tablo tarafından kesiliyordu.

## 0.70.1
- What's new: the button now opens the list of changes of the new version, also when the update is already downloaded. After an update, the app offers the list once. It is always available in Settings under About & updates.

### Türkçe
- Yenilikler: Düğme artık yeni sürümdeki değişikliklerin listesini açar; güncelleme önceden indirilmiş olsa da. Güncellemeden sonra liste bir kez önerilir. Ayarlar altındaki Hakkında ve güncellemeler bölümünden her zaman açılabilir.

## 0.70.0
- Privacy: a new section in Settings defines what is masked before a text is sent to the AI: passwords and tokens, email and IP addresses, card, account, ID and phone numbers.
- Privacy: names of customers, projects, systems or people can be added to your own list. The AI receives a placeholder, and the name is put back into its answer.
- Privacy: "Try it with a text" shows exactly what would be sent, and "Requests sent to the AI" lists every request with its purpose, server and size.
- Images: the app finds out whether the model can read images. A separate model for images can be selected.
- Fixed: clause and version numbers such as 5.3.1.1 were masked as IP addresses.
- Fixed: Settings stays open after saving.

### Türkçe
- Gizlilik: Ayarlar'daki yeni bölüm, bir metin yapay zekâya gönderilmeden önce nelerin maskeleneceğini belirler: parolalar ve belirteçler, e-posta ve IP adresleri, kart, hesap, kimlik ve telefon numaraları.
- Gizlilik: Müşteri, proje, sistem ve kişi adları kendi listenize eklenebilir. Yapay zekâya yer tutucu gönderilir, ad yanıta geri yazılır.
- Gizlilik: "Bir metinle dene" tam olarak neyin gönderileceğini gösterir; "Yapay zekâya gönderilen istekler" her isteği amacı, sunucusu ve boyutuyla listeler.
- Görseller: Uygulama, modelin görselleri okuyup okuyamadığını belirler. Görseller için ayrı bir model seçilebilir.
- Düzeltildi: 5.3.1.1 gibi madde ve sürüm numaraları IP adresi olarak maskeleniyordu.
- Düzeltildi: Kaydettikten sonra Ayarlar açık kalır.

## 0.69.0
- Specifications: Word lists and tables, PDF tables, Excel, CSV and Turkish documents are read more completely. What was left out is listed with the reason and can be added.
- Specifications: a new version of a document can replace the old one. Requirements keep their stories and results; changed ones and their drafts are marked.
- Specifications: requirements can be added, edited, split, merged and restored, and the result of the check can be overridden.
- Settings: issue types, link types, fields and severity values are selected from lists read from the Jira server.
- Texts: help, dialogs, settings and messages reviewed in English and Turkish.

### Türkçe
- Şartnameler: Word listeleri ve tabloları, PDF tabloları, Excel, CSV ve Türkçe belgeler daha eksiksiz okunur. Dışarıda bırakılanlar nedeniyle birlikte listelenir ve eklenebilir.
- Şartnameler: Bir belgenin yeni sürümü eskisinin yerine geçebilir. Gereksinimler hikâyelerini ve sonuçlarını korur; değişenler ve taslakları işaretlenir.
- Şartnameler: Gereksinimler eklenebilir, düzenlenebilir, bölünebilir, birleştirilebilir ve geri alınabilir; denetim sonucu değiştirilebilir.
- Ayarlar: Kayıt türleri, bağlantı türleri, alanlar ve önem değerleri Jira sunucusundan okunan listelerden seçilir.
- Metinler: Yardım, iletişim kutuları, ayarlar ve mesajlar İngilizce ve Türkçe olarak gözden geçirildi.

## 0.68.0
- Home: lists what others added or changed in Jira in your pinned projects, why it matters, and the next step for each issue.
- Pages: one side menu for all pages, one toolbar per page, and a more compact layout. Rare actions are in menus.

### Türkçe
- Ana sayfa: Sabitlenen projelerde başkalarının Jira'da eklediği veya değiştirdiği kayıtları, neden önemli olduklarını ve her kayıt için sonraki adımı listeler.
- Sayfalar: Tüm sayfalar için tek yan menü, sayfa başına tek araç çubuğu ve daha sade bir düzen. Seyrek kullanılan işlemler menülerdedir.

## 0.67.0
- Drafts: tell the AI what to change, for example "add more steps" or "that button is in the toolbar". The app lists what changed, and every change can be undone.

### Türkçe
- Taslaklar: Yapay zekâya neyi değiştireceğini yazın; örneğin "daha fazla adım ekle" veya "o düğme araç çubuğunda". Uygulama değişiklikleri listeler ve her değişiklik geri alınabilir.

## 0.66.0
- Specifications: from the document to Jira in six steps: requirements, stories, tests, end-to-end tests, groups, create.

### Türkçe
- Şartnameler: Belgeden Jira'ya altı adımda: gereksinimler, hikâyeler, testler, uçtan uca testler, gruplar, oluşturma.

## 0.65.0
- AI models: requests adapt to what the server accepts, and answers of many more models can be read.

### Türkçe
- Yapay zekâ modelleri: İstekler sunucunun kabul ettiği biçime uyarlanır ve çok daha fazla modelin yanıtı okunabilir.

## 0.64.0
- Finished stories count when the app looks for test links and missing stories.

### Türkçe
- Uygulama test bağlantılarını ve eksik hikâyeleri ararken tamamlanan hikâyeler de dikkate alınır.

## 0.63.0
- Bugs and NCRs: severity is offered by issue type and sent when the issue is created.

### Türkçe
- Hatalar ve NCR'ler: Önem derecesi kayıt türüne göre sunulur ve kayıt oluşturulurken gönderilir.

## 0.62.0
- Bugs and NCRs: drafts are complete with any AI model; before, some models put everything into the title.

### Türkçe
- Hatalar ve NCR'ler: Taslaklar her yapay zekâ modeliyle eksiksiz oluşur; önceden bazı modellerde her şey başlığa yazılıyordu.

## 0.61.0
- Notifications when a long job ends or a critical NCR appears.
- Release sign-off: up to six releases side by side.
- Specifications can be read from Confluence, and results of automated tests from JUnit files.

### Türkçe
- Uzun bir iş bittiğinde veya kritik bir NCR açıldığında bildirim gösterilir.
- Sürüm onayı: Altı sürüme kadar yan yana karşılaştırma.
- Şartnameler Confluence'tan, otomatik test sonuçları JUnit dosyalarından okunabilir.
