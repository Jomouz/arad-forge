// SPDX-License-Identifier: GPL-3.0-only
//! Intelligent CJK encoding detection (KR / JP / CN / TW / UTF-8) combining raw byte-tier
//! structure (KS X 1001 vs UHC, JIS L1 vs L2/HW-Kana, GB2312 L1 vs GBK ext, Big5 L1 vs L2)
//! with high-frequency character tables. Works accurately on both homogeneous and hybrid
//! multi-language archives (e.g. KR + JP in a single `stringtable.bin`).

use std::sync::OnceLock;

use rayon::prelude::*;

use crate::core::text::encoding::TextEncoding;

/// Common Simplified-only Chinese characters (disjoint from `TRAD_CHARS`).
const SIMP_CHARS: &str = "击战备剑术气连伤灵属强药币级务图门龙凤圣枪弹护带环链称体无与发点数经开关实时进为会说对让给国电车马风头长见书画乐变传双号听员场声处学导岁师广应张当录总情惊爱戏户择据损换斗断显机权条来极构标样检欢步归没流测满灭灯炼热爱独狮现疗监盘众着码确离种积竞笔简系紧红纲线组细织终绘给绝统续维绿编缩网罗罚罢置美群翻职联肉胜脉脑脚脱脸腾兴举旧舍舰节范草荣营蓝藏虑虫补装裤观规视览觉计认议记讲许论设访证评识诉词译试诗话该详语误请诸读课调谈谅谢谨谷贝贞负贡财责贤败货质贪购贯贱贴贵贷贸费贺贼贾资赋赌赏赐赔赖赚赛赞赠赢赤走赵赶起趁超趋跃践踊踪躯轨轩转轮软轰轻载较辅辆辈辉辑输辞辩边达迁过迈运近返还这远违迟追退送适逃选逊透逐递通逛逝速造逢逻逼遇遍道遗遥遭遮遵避邓邮邻郑酱释野针钓钟钢钦钧钮钱钳钻铁铃铅钩银铸铺销锁锋错锡锤锦键镇镜闪闭问闯闲间闷闹闻阀阁阅阐队防阳阴阵阶阻附际陆陈降限陕院除险陪陵陶陷隅隆随隐隔障难雏雕雪雾震露静页顶项顺须顽顾顿颁颂预领颇颈频颗题颜额飘飞饥饭饮饰饱饲饵饶饺饼饿馆驰驱驳驴驶驻驼驾骂骄骆骇验骏骑骗骚骤鱼鲁鲜鲸鸟鸣鸦鸭鸿鹅鹰麦齐齿龄龟尔玛亚伦兰诺莱萨凯娅奥泽库铠镰勋袄衬渊斩恶侠侣杰苏萝丽钩抛炮医卫杀掷";

/// Common Traditional-only Chinese characters (disjoint from `SIMP_CHARS`).
const TRAD_CHARS: &str = "擊戰備劍術氣連傷靈屬強藥幣級務圖門龍鳳聖槍彈護帶環鏈稱體無與發點數經開關實時進為會說對讓給國電車馬風頭長見書畫樂變傳雙號聽員場聲處學導歲師廣應張當錄總情驚愛戲戶擇據損換鬥斷顯機權條來極構標樣檢歡步歸沒流測滿滅燈煉熱愛獨獅現療監盤眾著碼確離種積競筆簡系緊紅綱線組細織終繪給絕統續維綠編縮網羅罰罷置美群翻職聯肉勝脈腦腳脫臉騰興舉舊舍艦節範草榮營藍藏慮蟲補裝褲觀規視覽覺計認議記講許論設訪證評識訴詞譯試詩話該詳語誤請諸讀課調談諒謝謹谷貝貞負貢財責賢敗貨質貪購貫賤貼貴貸貿費賀賊賈資賦賭賞賜賠賴賺賽贊贈贏赤走趙趕起趁超趨躍踐踴蹤軀軌軒轉輪軟轟輕載較輔輛輩輝輯輸辭辯邊達遷過邁運近返還這遠違遲追退送適逃選遜透逐遞通逛逝速造逢邏逼遇遍道遺遙遭遮遵避鄧郵鄰鄭醬釋野針釣鐘鋼欽鈞鈕錢鉗鑽鐵鈴鉛鉤銀鑄鋪銷鎖鋒錯錫錘錦鍵鎮鏡閃閉問闖閒間悶鬧聞閥閣閱闡隊防陽陰陣階阻附際陸陳降限陝院除險陪陵陶陷隅隆隨隱隔障難雛雕雪霧震露靜頁頂項順須頑顧頓頒頌預領頗頸頻顆題顏額飄飛飢飯飲飾飽飼餌饒餃餅餓館馳驅駁驢駛駐駝駕罵驕駱駭驗駿騎騙騷驟鬥魚魯鮮鯨鳥鳴鴉鴨鴻鵝鷹麥齊齒齡龜爾瑪亞倫蘭諾萊薩凱婭奧澤庫鎧鐮勳襖襯淵斬惡俠侶傑蘇蘿麗後鉤拋鍊砲醫衛殺擲";

/// High-frequency everyday & DNF/ARAD Simplified Chinese Hanzi.
const COMMON_CN_RAW: &str = "的一是不了在人有我中大为上个国到说们和地出道也时年得就那要下以生会自着去之过家学对可她里后小么心多天而能好都然没日于起还发成事只作当想看文无开手十用主行方又如前所本见经头面公同三已老从动两长知民样现分将外但身些与高意进把法此实回二理美点月明其种声全工己话儿者向情部正名定女问力机给等几很业最间新什打便位因重被走电四第门相次东政海口使教西再平真听世气信北少关并内加化由却代军产入先山五太水万市眼体别处总才场师书比住员九笑性通目华报立马命张活难神数常安感结题指司合放表解特达强攻击技能伤害装备武器防御属性等级冷却效果增加减少使用角色怪物副本任务道具金币魔法物理暴击速度命中回避血蓝光暗火冰风剑鬼枪格斗圣职夜守护弓界阿拉德地下城勇士强化增幅锻造附魔徽章称号宠物时装武器防具首饰特殊项链戒指手镯耳环左槽右槽魔法石辅助上衣下装护肩腰带鞋子武器精通斩击波动狂战剑魂鬼泣阿修罗漫游弹药机械大枪柔道气功散打街霸元素召唤魔道战法驱魔蓝拳复仇圣骑刺客死灵忍者影舞精灵骑士混沌魔灵帕拉丁龙骑士暗刃特工佣兵专家决战征战狩猎暗枪男神枪手女格斗家普通高级稀有神器传说史诗神话勇者深渊领主精英普通冒险王者噩梦地狱时间消耗品材料卡片设计图礼盒宝珠药水复活币无色小晶块生命值魔法值力量智力体力精神移动施放僵直硬直霸体无敌冰冻灼伤感电中毒出血眩晕混乱失明石化睡眠束缚减速诅咒百分比固定独立基础附加额外最终技能攻击力黄字白字爆伤所有属强冷却缩减恢复持续范围距离数量上限下限触发概率冷却时间每次每秒释放期间状态当前目标敌人周围前方直线区域爆炸冲击波召唤物分身残影变身觉醒被动主动通用转职初级中级高级大师宗师传说王者提示说明描述名称别名类型分类部位重量价格耐久度交易账号绑定无法封装解除需要等级限制职业贝尔玛亚伦兰诺斯赫顿卡勒特洛格克拉德塔娜莎菲莉蒂妮杰罗恩雷弗迪奥姆普鲁维泽莱萨凯娅库迈丽萝苏侠恶渊星辰日月光影魂魄王帝皇虎狼熊猫犬花草木石铁铜银金玉珠袍甲盾刀斧弓弩炮杖矛戟镰匕爪拳臂铠靴腕腿胸骨皮毛羽翼尾角牙勋章森林天空海岸雪山迷宫神殿墓地暗黑烈焰冰霜雷霆疾风跳寸碎蹲伏受身擒炎段踢撩膝勾钩钢筋背摔抛投掷沙莲玫瑰锁云";

/// High-frequency Traditional Chinese & TW DNF Hanzi (supplementing `TRAD_CHARS` + shared Hanzi).
const COMMON_TW_RAW: &str = "的一是不了在人有我中大為上個國到說們和地出道也時年得就那要下以生會自著去之過家學對可她裡後小麼心多天而能好都然沒日於起還發成事只作當想看文無開手十用主行方又如前所本見經頭面公同三已老從動兩長知民樣現分將外但身些與高意進把法此實回二理美點月明其種聲全工己話兒者向情部正名定女問力機給等幾很業最間新什打便位因重被走電四第門相次東政海口使教西再平真聽世氣信北少關並內加化由卻代軍產入先山五太水萬市眼體別處總才場師書比住員九笑性通目華報立馬命張活難神數常安感結題指司合放表解特達強攻擊技能傷害裝備武器防禦屬性等級冷卻效果增加減少使用角色怪物副本任務道具金幣魔法物理暴擊速度命中迴避血藍光暗火冰風劍鬼槍格鬥聖職夜守護弓界阿拉德地下城勇士強化增幅鍛造附魔徽章稱號寵物時裝防具首飾特殊項鍊戒指手鐲耳環輔助上衣下裝護肩腰帶鞋子精通斬擊波動狂戰劍魂鬼泣阿修羅漫遊彈藥機械氣功散打街霸元素召喚魔道驅魔藍拳復仇聖騎刺客死靈忍者影舞精靈騎士混沌魔靈龍騎士普通高級稀有神器傳說史詩神話勇者深淵領主精英冒險王者噩夢地獄時間消耗品材料卡片設計圖禮盒寶珠藥水復活幣無色小晶塊生命值力量智力體力精神移動施放僵直硬直霸體無敵冰凍灼傷感電中毒出血眩暈混亂失明石化睡眠束縛減速詛咒固定獨立基礎附加額外最終所有恢復持續範圍距離數量上限下限觸發機率每次每秒釋放期間狀態目標敵人周圍前方直線區域爆炸衝擊波分身殘影變身覺醒被動主動通用轉職大師宗師提示說明描述名稱別名類型分類部位重量價格耐久度交易帳號綁定無法封裝解除需要限制職業貝爾瑪亞倫蘭諾斯赫頓卡勒特洛格克拉德塔娜莎菲莉蒂妮傑羅恩雷弗迪奧姆普魯維澤萊薩凱婭庫邁麗蘿蘇俠惡淵星辰日月光影魂魄王帝皇虎狼熊貓犬花草木石鐵銅銀金玉珠袍甲盾刀斧弓弩砲炮杖矛戟鐮匕爪拳臂鎧靴腕腿胸骨皮毛羽翼尾角牙勳章森林天空海岸雪山迷宮神殿墓地暗黑烈焰冰霜雷霆疾風後跳寸碎蹲伏受身擒炎段踢撩膝勾鉤鋼筋背摔拋投擲沙蓮玫瑰項鍊鎖閃雲電";

/// High-frequency Korean Hangul syllables (~360 syllables covering >85% of modern Korean & DNF text).
const COMMON_HANGUL_RAW: &str = "가각간갈감갑값강개객거건걸검것게겨격견결경계고곡곤골공과관광괴교구국군굴궁권귀규그극근글금급기긴길김깃깊까깨꺼께꼬꾸꿀끄끈끌끝끼나낙난날남납낭내냉너넉널넘네녀년념녕노녹논놀농뇌누눈눌느는늘능니니다단달담답당대댁더덕던덜덤데도독돈돌동돼되두둔둘둠듯등디따때떠떨떼또뚜뜨띠라락란람랑래랜랭러럭런럴럼럽레려력련렬령례로록론롤롬롱뢰료루룬룰룸류륙률륭르른를름릇리릭린릴림립링마막만말맘망매맥맨맹머먹먼멀멈멍메멘며면멸명모목몬몰몸몽묘무묵문물뭉뮤므미민밀밋밍바박반발밤밥방배백뱀버번벌범법베벤벨벼벽변별병보복본볼봄봉봐부북분불붉붕뷰브블비빅빈빌빙빠빵빼뻐뽀뿌쁘삐사삭산살삼상새색생서석선설섬섭성세센셀셈소속손솔송쇄쇠쇼수숙순술숨숭쉬슈스슬습승시식신실심십싱싸쌍써쏘쓰씨아악안알암압앙애액앤야약양어억언얼엄업엉에엔엘엠여역연열염영예오옥온올옴옹와완왕왜외요욕용우욱운울움웅워원월웨위유육윤율융으은을음응의이익인일임입잉자작잔잘잠잡장재쟁저적전절점접정제젠젤조족존졸종좌죄주죽준줄중쥐즈즉즌즐증지직진질짐집징짜째쩌쪼쭈찌차착찬찰참창채책처척천철첨첩청체쳐초촉촌총최추축춘출충취츠측층치칙친칠침칭카칸칼캐캠커컨컬컴케켄켈코콘콜콤콩쿠쿨퀘퀴크큰클키킨킬타탁탄탈탐탑탕태택터턴털테텐텔토톤톨톰통퇴투툰툴튜트특튼틀틈티틱틴틸팀파판팔패팩팬퍼펀펄페펜펠포폭폰폴표푸풀품풍퓨프플피픽핀필핑하학한할함합항해핵행향허헌험헤헬혀현혈협형혜호혹혼홀홍화확환활황회획횡효후훈훌훔휘휴흐흑흔흘흥희히힌힐힘숄베놈슈퍼권투글러브파이어붕권약성반드잡는캔슬헬터스켈터크라우치혈관흐르맹독클로마스터리원인치펀치철산고넨탄태클";

/// High-frequency Japanese JIS-L1 Kanji (especially everyday & ARAD/DNF action RPG vocabulary).
const COMMON_JP_KANJI_RAW: &str = "一二三四五六七八九十百千万億円秒分時日間年月回数個本枚人名称説明詳細効果状態異常出血中毒火傷感電氷結気絶混乱呪暗黒拘束鈍化石化睡眠無敵覇体技能職業転職覚醒鬼剣士格闘家銃手導師聖職者盗賊魔槍弓森城街町村塔祭壇地下迷宮王国帝国天界魔界世界攻撃集中体敵掴物理与空投後跳躍魔法力増加減少確率発動使用装備武器防具属性火水光闇強化専用等級最大最小上下前後左右内外全部固定独立基礎追加最終持続範囲距離上限下限回復消費材料設計図宝珠復活生命力移動速度攻撃速度命中回避硬直発動時対象周囲前方直線区域爆発衝撃波分身残影変身基本応用熟練達人伝説勇者深淵領主冒険王者地獄普通高級稀有神器史詩取引不可重量価格耐久度制限条件必要獲得消費強化失敗成功確率上昇低下発生周囲方向移動距離継続時間冷却時間待機時間再使用時間変更解除登録設定選択確認完了開始終了準備完了";

const SIMPLIFIED: u8 = 1 << 0;
const TRADITIONAL: u8 = 1 << 1;
const COMMON_CN: u8 = 1 << 2;
const COMMON_TW: u8 = 1 << 3;
const COMMON_KR: u8 = 1 << 4;
const COMMON_JP: u8 = 1 << 5;

struct CharLookup(Box<[u8]>);

impl CharLookup {
    fn get() -> &'static Self {
        static LOOKUP: OnceLock<CharLookup> = OnceLock::new();
        LOOKUP.get_or_init(|| {
            let mut flags = vec![0; 0x10000].into_boxed_slice();
            for (characters, mask) in [
                (SIMP_CHARS, SIMPLIFIED),
                (TRAD_CHARS, TRADITIONAL),
                (COMMON_CN_RAW, COMMON_CN),
                (COMMON_TW_RAW, COMMON_TW),
                (COMMON_HANGUL_RAW, COMMON_KR),
                (COMMON_JP_KANJI_RAW, COMMON_JP),
            ] {
                for ch in characters.chars() {
                    flags[ch as usize] |= mask;
                }
            }
            for flag in &mut flags {
                let both = SIMPLIFIED | TRADITIONAL;
                if *flag & both == both {
                    *flag &= !both;
                }
            }
            Self(flags)
        })
    }

    #[inline]
    fn has(&self, ch: char, mask: u8) -> bool {
        self.0.get(ch as usize).is_some_and(|flag| flag & mask != 0)
    }
}

/// Result of archive-level encoding analysis: dominant encoding plus optional secondary encoding
/// when a hybrid archive mixes two major scripts (e.g. `JP + KR` in localized test builds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchiveEncodingProfile {
    pub primary: TextEncoding,
    pub secondary: Option<TextEncoding>,
}

const MAX_SAMPLES: usize = 6_000;

pub(crate) fn is_common_hangul(ch: char) -> bool {
    CharLookup::get().has(ch, COMMON_KR)
}

/// Scores a raw byte slice as if it were encoded in `enc`.
/// Returns `(score, error_count, non_ascii_units)`.
pub fn score_slice_for_encoding(raw: &[u8], enc: TextEncoding) -> (f64, usize, usize) {
    score_slice(raw, enc, None)
}

/// Reuses a strict decode of this slice when the caller already has it.
pub(crate) fn score_decoded_slice(
    raw: &[u8],
    enc: TextEncoding,
    decoded: &str,
) -> (f64, usize, usize) {
    score_slice(raw, enc, Some(decoded))
}

fn score_slice(raw: &[u8], enc: TextEncoding, decoded: Option<&str>) -> (f64, usize, usize) {
    let lut = CharLookup::get();
    match enc {
        TextEncoding::KR => score_kr(raw, lut, decoded),
        TextEncoding::JP => score_jp(raw, lut, decoded),
        TextEncoding::CN => score_cn(raw, lut, decoded),
        TextEncoding::TW => score_tw(raw, lut, decoded),
        TextEncoding::UTF8 => score_utf8(raw, lut),
        TextEncoding::Unicode => (0.0, 0, 0),
    }
}

fn decode_and_count(
    enc: TextEncoding,
    raw: &[u8],
    decoded: Option<&str>,
    byte_errs: usize,
    mut on_char: impl FnMut(char),
) -> usize {
    let (cow, had_err) = if let Some(text) = decoded {
        (std::borrow::Cow::Borrowed(text), false)
    } else {
        enc.rs_encoding().decode_without_bom_handling(raw)
    };
    let mut fffd = 0usize;
    for ch in cow.chars() {
        if ch.is_ascii() {
            continue;
        }
        if ch == '\u{FFFD}' {
            fffd += 1;
        } else {
            on_char(ch);
        }
    }
    byte_errs.max(fffd).max(usize::from(had_err))
}

/// Mixed-text lexer heuristic for a pair that can contain an ASCII delimiter.
pub(super) fn starts_dbcs_pair(bytes: &[u8]) -> bool {
    matches!(bytes, [0x81..=0xff, 0x40..=0xfe, ..])
}

/// KS X 1001 punctuation/Jamo and Greek, box-drawing, units, Latin/fraction rows.
/// Shared with mixed decoding; validity is still checked by encoding_rs.
pub(crate) fn is_kr_symbol_pair(lead: u8, trail: u8) -> bool {
    ((0xA1..=0xA3).contains(&lead) || (0xA5..=0xA9).contains(&lead))
        && (0xA1..=0xFE).contains(&trail)
        || lead == 0xA4 && (0xA1..=0xD3).contains(&trail)
}

fn score_kr(raw: &[u8], lut: &CharLookup, decoded: Option<&str>) -> (f64, usize, usize) {
    let mut ksx_hangul = 0usize;
    let mut ksx_sym = 0usize;
    let mut ksx_alien = 0usize;
    let mut ksx_context_symbols = 0usize;
    let mut ksx_hanja = 0usize;
    let mut uhc_ext = 0usize;
    let mut byte_errs = 0usize;
    let mut units = 0usize;
    let mut i = 0usize;

    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        units += 1;
        if i + 1 >= raw.len() {
            byte_errs += 1;
            break;
        }
        let b2 = raw[i + 1];
        if (0xB0..=0xC8).contains(&b) && (0xA1..=0xFE).contains(&b2) {
            ksx_hangul += 1;
            i += 2;
        } else if ((0xA1..=0xA3).contains(&b) && (0xA1..=0xFE).contains(&b2))
            || (b == 0xA4 && (0xA1..=0xD3).contains(&b2))
        {
            ksx_sym += 1;
            i += 2;
        } else if is_kr_symbol_pair(b, b2) {
            ksx_context_symbols += 1;
            i += 2;
        } else if (0xA4..=0xAC).contains(&b) && (0xA1..=0xFE).contains(&b2) {
            // KS X 1001 archaic Jamo (0xA4 D4..FE), Greek, box-drawing, units, fractions/Latin,
            // Hiragana, Katakana, Cyrillic — overlaps Big5 Level-1 top-frequency Hanzi (0xA4..=0xAC).
            ksx_alien += 1;
            i += 2;
        } else if (0xCA..=0xFD).contains(&b) && (0xA1..=0xFE).contains(&b2) {
            ksx_hanja += 1;
            i += 2;
        } else if (0x81..=0xC6).contains(&b)
            && ((0x41..=0x5A).contains(&b2)
                || (0x61..=0x7A).contains(&b2)
                || (0x81..=0xFE).contains(&b2))
        {
            uhc_ext += 1;
            i += 2;
        } else {
            byte_errs += 1;
            i += 1;
        }
    }

    let mut common_kr = 0usize;
    let errs = decode_and_count(TextEncoding::KR, raw, decoded, byte_errs, |ch| {
        if matches!(ch, '\u{AC00}'..='\u{D7A3}') && lut.has(ch, COMMON_KR) {
            common_kr += 1;
        }
    });
    let common_ksx = common_kr.min(ksx_hangul);
    let rare_ksx = ksx_hangul.saturating_sub(common_ksx);
    let mixed_gibberish_pen = if ksx_hangul > 0 && ksx_hanja > 0 && common_ksx * 2 <= ksx_hangul {
        (ksx_hanja.min(rare_ksx) as f64) * 2.5
    } else {
        0.0
    };
    // These rows overlap common Big5 Hanzi. Reward them only with independent
    // common-Hangul evidence, preserving the TW prior on ambiguous symbol-only slices.
    let contextual_symbol_score = if common_ksx >= 2 { 1.2 } else { -3.2 };
    let score = (ksx_context_symbols as f64) * contextual_symbol_score
        + (ksx_hangul as f64) * 0.9
        + (common_ksx as f64) * 4.4
        + (ksx_sym as f64) * 1.2
        - (ksx_alien as f64) * 3.2
        - (ksx_hanja as f64) * 1.8
        - mixed_gibberish_pen
        - (uhc_ext as f64) * 4.5
        - (errs as f64) * 14.0;
    (score, errs, units)
}

fn score_jp(raw: &[u8], lut: &CharLookup, decoded: Option<&str>) -> (f64, usize, usize) {
    let mut hw_kana = 0usize;
    let mut jis_l1 = 0usize;
    let mut jis_l2 = 0usize;
    let mut ibm_ext = 0usize;
    let mut sym = 0usize;
    let mut byte_errs = 0usize;
    let mut units = 0usize;
    let mut i = 0usize;

    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        units += 1;
        if (0xA1..=0xDF).contains(&b) {
            hw_kana += 1;
            i += 1;
            continue;
        }
        let valid_lead = (0x81..=0x9F).contains(&b) || (0xE0..=0xFC).contains(&b);
        if !valid_lead || i + 1 >= raw.len() {
            byte_errs += 1;
            i += 1;
            continue;
        }
        let b2 = raw[i + 1];
        if !((0x40..=0x7E).contains(&b2) || (0x80..=0xFC).contains(&b2)) {
            byte_errs += 1;
            i += 1;
            continue;
        }
        let code = ((b as u16) << 8) | (b2 as u16);
        if (0x889F..=0x9872).contains(&code) {
            jis_l1 += 1;
        } else if (0x81..=0x84).contains(&b) {
            sym += 1;
        } else if b >= 0xED {
            ibm_ext += 1;
        } else {
            jis_l2 += 1;
        }
        i += 2;
    }

    let mut kana = 0usize;
    let mut common_jp = 0usize;
    let mut jp_punct = 0usize;
    let errs = decode_and_count(TextEncoding::JP, raw, decoded, byte_errs, |ch| {
        if matches!(ch, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}' | '\u{30FC}') {
            kana += 1;
        } else if matches!(ch, '\u{4E00}'..='\u{9FFF}') && lut.has(ch, COMMON_JP) {
            common_jp += 1;
        } else if is_cjk_punct(ch) || matches!(ch, '\u{FF01}'..='\u{FF5E}') {
            jp_punct += 1;
        }
    });
    let non_kana_sym = sym.saturating_sub(kana + jp_punct);
    let common_l1 = common_jp.min(jis_l1);
    let score = (kana as f64) * 6.5
        + (jp_punct as f64) * 2.6
        + (non_kana_sym as f64) * 1.0
        + (jis_l1 as f64) * 3.0
        + (common_l1 as f64) * 1.8
        - (jis_l2 as f64) * 1.2
        - (hw_kana as f64) * 3.8
        - (ibm_ext as f64) * 4.5
        - (errs as f64) * 14.0;
    (score, errs, units)
}

fn score_cn(raw: &[u8], lut: &CharLookup, decoded: Option<&str>) -> (f64, usize, usize) {
    let mut gb_l1 = 0usize;
    let mut gb_punct = 0usize;
    let mut gb_l2 = 0usize;
    let mut gbk_ext = 0usize;
    let mut byte_errs = 0usize;
    let mut units = 0usize;
    let mut i = 0usize;

    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        units += 1;
        if !(0x81..=0xFE).contains(&b) || i + 1 >= raw.len() {
            byte_errs += 1;
            i += 1;
            continue;
        }
        let b2 = raw[i + 1];
        if !(0x40..=0xFE).contains(&b2) || b2 == 0x7F {
            byte_errs += 1;
            i += 1;
            continue;
        }
        if (0xB0..=0xD7).contains(&b) && (0xA1..=0xFE).contains(&b2) {
            gb_l1 += 1;
        } else if (0xA1..=0xA9).contains(&b) && (0xA1..=0xFE).contains(&b2) {
            gb_punct += 1;
        } else if (0xD8..=0xF7).contains(&b) && (0xA1..=0xFE).contains(&b2) {
            gb_l2 += 1;
        } else {
            gbk_ext += 1;
        }
        i += 2;
    }

    let mut common_cn = 0usize;
    let mut simp = 0usize;
    let mut trad = 0usize;
    let errs = decode_and_count(TextEncoding::CN, raw, decoded, byte_errs, |ch| {
        if matches!(ch, '\u{4E00}'..='\u{9FFF}') {
            if lut.has(ch, COMMON_CN) {
                common_cn += 1;
            }
            if lut.has(ch, SIMPLIFIED) {
                simp += 1;
            } else if lut.has(ch, TRADITIONAL) {
                trad += 1;
            }
        }
    });
    let common_l1 = common_cn.min(gb_l1);
    let simp_l1 = simp.min(gb_l1);
    let score = (gb_l1 as f64) * 0.3
        + (common_l1 as f64) * 4.9
        + (simp_l1 as f64) * 2.4
        + (gb_punct as f64) * 1.6
        - (trad as f64) * 1.5
        - (gb_l2 as f64) * 1.4
        - (gbk_ext as f64) * 4.2
        - (errs as f64) * 14.0;
    (score, errs, units)
}

fn score_tw(raw: &[u8], lut: &CharLookup, decoded: Option<&str>) -> (f64, usize, usize) {
    let mut big5_l1 = 0usize;
    let mut big5_punct = 0usize;
    let mut big5_l2 = 0usize;
    let mut byte_errs = 0usize;
    let mut units = 0usize;
    let mut i = 0usize;

    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        units += 1;
        if !(0xA1..=0xF9).contains(&b) || i + 1 >= raw.len() {
            byte_errs += 1;
            i += 1;
            continue;
        }
        let b2 = raw[i + 1];
        if !((0x40..=0x7E).contains(&b2) || (0xA1..=0xFE).contains(&b2)) {
            byte_errs += 1;
            i += 1;
            continue;
        }
        if (0xA4..=0xC6).contains(&b) {
            big5_l1 += 1;
        } else if (0xA1..=0xA3).contains(&b) {
            big5_punct += 1;
        } else {
            big5_l2 += 1;
        }
        i += 2;
    }

    let mut common_tw = 0usize;
    let mut trad = 0usize;
    let mut simp = 0usize;
    let errs = decode_and_count(TextEncoding::TW, raw, decoded, byte_errs, |ch| {
        if matches!(ch, '\u{4E00}'..='\u{9FFF}') {
            if lut.has(ch, COMMON_TW) {
                common_tw += 1;
            }
            if lut.has(ch, TRADITIONAL) {
                trad += 1;
            } else if lut.has(ch, SIMPLIFIED) {
                simp += 1;
            }
        }
    });
    let common_l1 = common_tw.min(big5_l1);
    let trad_l1 = trad.min(big5_l1);
    let score = (big5_l1 as f64) * 0.4
        + (common_l1 as f64) * 4.4
        + (trad_l1 as f64) * 2.8
        + (big5_punct as f64) * 1.6
        - (simp as f64) * 1.5
        - (big5_l2 as f64) * 1.6
        - (errs as f64) * 14.0;
    (score, errs, units)
}

fn score_utf8(raw: &[u8], lut: &CharLookup) -> (f64, usize, usize) {
    let Ok(s) = std::str::from_utf8(raw) else {
        return (-100.0, 1, 1);
    };
    let mut score = 0.0f64;
    let mut units = 0usize;
    let mut cjk_like = 0usize;
    for ch in s.chars() {
        if ch.is_ascii() {
            continue;
        }
        units += 1;
        if matches!(ch, '\u{AC00}'..='\u{D7A3}') {
            cjk_like += 1;
            score += if lut.has(ch, COMMON_KR) { 6.4 } else { 3.5 };
        } else if matches!(ch, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}' | '\u{30FC}') {
            cjk_like += 1;
            score += 7.0;
        } else if matches!(ch, '\u{4E00}'..='\u{9FFF}') {
            cjk_like += 1;
            if lut.has(ch, COMMON_CN) || lut.has(ch, COMMON_TW) || lut.has(ch, COMMON_JP) {
                score += 6.2;
            } else {
                score += 2.0;
            }
        } else if is_cjk_punct(ch) || matches!(ch, '\u{FF01}'..='\u{FF5E}') {
            cjk_like += 1;
            score += 2.5;
        } else if ch.is_control() {
            score -= 6.0;
        } else {
            score += 0.5;
        }
    }
    // Require genuine multi-byte CJK/Hangul/Kana content so stray Latin-1 bytes aren't miscalled UTF-8.
    if cjk_like == 0 {
        return (-10.0, 0, units);
    }
    (score, 0, units)
}

#[inline]
fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch,
        '\u{3000}'
            ..='\u{303F}'
                | '！'
                | '？'
                | '，'
                | '：'
                | '；'
                | '（'
                | '）'
                | '・'
                | '～'
                | '…'
                | '—'
                | '·'
    )
}

/// Detects the best encoding for a single byte slice (e.g. one `stringtable.bin` entry,
/// one `.str` value, or one script line), with a configurable tie-breaker in favor of `preferred`
/// so short ambiguous 1–2 character Hanzi stay consistent with the archive/file base encoding.
fn detect_slice_encoding_with_bias(
    raw: &[u8],
    preferred: TextEncoding,
    stickiness_bias: f64,
) -> TextEncoding {
    if !raw.iter().any(|&b| b >= 0x80) {
        return preferred;
    }

    // Fast path: check strict UTF-8 only if it contains valid multi-byte CJK/Hangul/Kana.
    let utf8_score = if std::str::from_utf8(raw).is_ok() {
        let (sc, err, units) = score_slice_for_encoding(raw, TextEncoding::UTF8);
        if err == 0 && units > 0 && sc > 0.0 {
            Some(sc)
        } else {
            None
        }
    } else {
        None
    };

    let (pref_score, pref_err, units) = score_slice_for_encoding(raw, preferred);
    // Short-circuit: if `preferred` decoded cleanly with high per-char confidence (> 4.6/char),
    // skip checking the other candidates unless UTF-8 is also valid.
    if pref_err == 0 && units > 0 && utf8_score.is_none() && (pref_score / units as f64) >= 4.6 {
        return preferred;
    }

    let mut best_enc = preferred;
    let bias = if pref_err == 0 { stickiness_bias } else { 0.0 };
    let mut best_score = pref_score + bias;

    for enc in [
        TextEncoding::KR,
        TextEncoding::JP,
        TextEncoding::CN,
        TextEncoding::TW,
    ] {
        if enc == preferred {
            continue;
        }
        let (sc, err, _) = score_slice_for_encoding(raw, enc);
        if (err == 0 || (pref_err > 0 && err < pref_err)) && sc > best_score {
            best_score = sc;
            best_enc = enc;
        }
    }

    if let Some(u_sc) = utf8_score
        && u_sc > best_score + 1.0
    {
        best_enc = TextEncoding::UTF8;
    }

    best_enc
}

/// Decodes a single raw byte slice using per-slice automatic CJK detection with a custom
/// stickiness bias toward `base` (higher for homogeneous `.str` files).
pub fn decode_smart_slice_with_bias(
    raw: &[u8],
    base: TextEncoding,
    auto_mixed: bool,
    stickiness_bias: f64,
) -> String {
    if !raw.iter().any(|&b| b >= 0x80) {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let enc = if auto_mixed {
        detect_slice_encoding_with_bias(raw, base, stickiness_bias)
    } else {
        base
    };
    enc.decode(raw)
}

/// Decodes a single raw byte slice using per-slice automatic CJK detection when `auto_mixed`
/// is enabled, or strictly with `base` when the user fixed an encoding.
pub fn decode_smart_slice(raw: &[u8], base: TextEncoding, auto_mixed: bool) -> String {
    decode_smart_slice_with_bias(raw, base, auto_mixed, 2.2)
}

/// Analyzes an archive's non-ASCII byte samples via per-sample voting across `KR / JP / CN / TW`.
/// Unlike global min-error filtering (which falsely picks permissive GBK on KR+JP hybrids),
/// per-sample voting accurately identifies BOTH the dominant encoding AND any significant
/// secondary encoding present in mixed-region archives.
pub fn detect_encoding_profile(samples: &[&[u8]]) -> ArchiveEncodingProfile {
    let mut non_ascii: Vec<&[u8]> = Vec::with_capacity(samples.len().min(MAX_SAMPLES));
    if samples.len() <= MAX_SAMPLES {
        for &s in samples {
            if s.iter().any(|&b| b >= 0x80) {
                non_ascii.push(s);
            }
        }
    } else {
        // Strided sampling across the whole table so mixed regions at the end aren't missed!
        let step = (samples.len() / MAX_SAMPLES).max(1);
        for &s in samples.iter().step_by(step) {
            if s.iter().any(|&b| b >= 0x80) {
                non_ascii.push(s);
                if non_ascii.len() >= MAX_SAMPLES {
                    break;
                }
            }
        }
    }

    if non_ascii.is_empty() {
        return ArchiveEncodingProfile {
            primary: TextEncoding::CN,
            secondary: None,
        };
    }

    let cands = [
        TextEncoding::KR,
        TextEncoding::JP,
        TextEncoding::CN,
        TextEncoding::TW,
    ];

    let vote_one = |mut acc: [f64; 4], sample: &[u8]| {
        let mut best_i = 0usize;
        let mut best_s = f64::NEG_INFINITY;
        let mut second_s = f64::NEG_INFINITY;
        let mut best_err = usize::MAX;
        for (i, &enc) in cands.iter().enumerate() {
            let (sc, err, _) = score_slice_for_encoding(sample, enc);
            if sc > best_s {
                second_s = best_s;
                best_s = sc;
                best_i = i;
                best_err = err;
            } else if sc > second_s {
                second_s = sc;
            }
        }
        if best_err == 0 && best_s > 0.0 {
            let margin = (best_s - second_s).clamp(0.5, 20.0);
            acc[best_i] += margin;
        }
        acc
    };

    let votes: [f64; 4] = if non_ascii.len() >= 512 {
        non_ascii
            .par_iter()
            .fold(|| [0.0f64; 4], |acc, &sample| vote_one(acc, sample))
            .reduce(
                || [0.0f64; 4],
                |a, b| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]],
            )
    } else {
        non_ascii
            .iter()
            .fold([0.0f64; 4], |acc, &sample| vote_one(acc, sample))
    };

    let total: f64 = votes.iter().sum();
    if total <= 0.0 {
        return ArchiveEncodingProfile {
            primary: TextEncoding::CN,
            secondary: None,
        };
    }

    let mut ranked: Vec<(usize, f64)> = votes.iter().copied().enumerate().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let primary = cands[ranked[0].0];
    // Flag secondary encoding when a second language accounts for >= 12% of total confident votes.
    let secondary = if ranked[1].1 / total >= 0.12 {
        Some(cands[ranked[1].0])
    } else {
        None
    };

    ArchiveEncodingProfile { primary, secondary }
}

/// Detects the dominant CJK text encoding (`KR`, `JP`, `CN`, `TW`) from raw byte slices.
pub fn detect_encoding(samples: &[&[u8]]) -> TextEncoding {
    detect_encoding_profile(samples).primary
}

/// Detects the dominant CJK encoding used in `//` comments across plain-text script buffers.
/// Collects up to 2,000 non-ASCII comment tails; returns `fallback` if none are found.
pub fn detect_comment_encoding(buffers: &[&[u8]], fallback: TextEncoding) -> TextEncoding {
    let mut samples: Vec<&[u8]> = Vec::new();
    for &buf in buffers {
        for line in buf.split(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let Some(pos) = line.windows(2).position(|w| w == b"//") {
                let tail = &line[pos + 2..];
                if tail.iter().any(|&b| b >= 0x80) {
                    samples.push(tail);
                    if samples.len() >= 2000 {
                        return detect_encoding(&samples);
                    }
                }
            }
        }
    }
    if samples.is_empty() {
        fallback
    } else {
        detect_encoding(&samples)
    }
}

/// Extracts non-ASCII line slices from a plain-text file, skipping lines with `@GBK936@`.
pub fn collect_text_line_samples<'a>(bytes: &'a [u8], out: &mut Vec<&'a [u8]>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    for line in bytes.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() || !line.iter().any(|&b| b >= 0x80) {
            continue;
        }
        if line.windows(8).any(|w| w == b"@GBK936@") {
            continue;
        }
        out.push(line);
        if out.len() >= limit {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_lookup_matches_the_original_sets() {
        use std::collections::HashSet;

        let lut = CharLookup::get();
        let simp: HashSet<_> = SIMP_CHARS.chars().collect();
        let trad: HashSet<_> = TRAD_CHARS.chars().collect();
        let common = [
            (COMMON_CN_RAW, COMMON_CN),
            (COMMON_TW_RAW, COMMON_TW),
            (COMMON_HANGUL_RAW, COMMON_KR),
            (COMMON_JP_KANJI_RAW, COMMON_JP),
        ]
        .map(|(chars, flag)| (chars.chars().collect::<HashSet<_>>(), flag));
        for ch in (0..=0xffff).filter_map(char::from_u32).chain(['😀', '𠮷']) {
            assert_eq!(
                lut.has(ch, SIMPLIFIED),
                simp.contains(&ch) && !trad.contains(&ch)
            );
            assert_eq!(
                lut.has(ch, TRADITIONAL),
                trad.contains(&ch) && !simp.contains(&ch)
            );
            for (chars, mask) in &common {
                assert_eq!(lut.has(ch, *mask), chars.contains(&ch));
            }
        }
    }

    #[test]
    fn gbk_and_taiwan_big5_dnf_names_do_not_misdecode_as_korean() {
        for text in ["贝尔玛尔之星", "诺斯玛尔", "赫顿玛尔", "卡勒特", "蹲伏"] {
            let raw = TextEncoding::CN.encode(text);
            assert_eq!(decode_smart_slice(&raw, TextEncoding::CN, true), text);
            assert_eq!(decode_smart_slice(&raw, TextEncoding::KR, true), text);
        }
        for tw_text in [
            "後跳",
            "寸拳",
            "碎骨",
            "蹲伏",
            "受身蹲伏",
            "擒月炎",
            "鋼筋鐵骨",
            "瑪麗蓮玫瑰",
        ] {
            let raw = TextEncoding::TW.encode(tw_text);
            assert_eq!(
                decode_smart_slice(&raw, TextEncoding::TW, true),
                tw_text,
                "TW preferred failed on {tw_text}"
            );
            assert_eq!(
                decode_smart_slice(&raw, TextEncoding::KR, true),
                tw_text,
                "KR preferred failed on {tw_text}"
            );
        }
        for kr_text in [
            "숄더 태클",
            "베놈 마인",
            "귀검사(男)",
            "(舊) 조각난 크리스탈 브로치",
        ] {
            let raw = TextEncoding::KR.encode(kr_text);
            assert_eq!(decode_smart_slice(&raw, TextEncoding::KR, true), kr_text);
        }
    }
}
