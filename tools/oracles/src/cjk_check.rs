//! `cjk-check`: `sniff-rs graph` finds similar documents in languages written
//! without spaces.
//!
//!   oracles cjk-check [--bin PATH] [--baseline OTHER_BIN] [--docs N]
//!
//! For Chinese, Japanese, Korean and Thai, four topics (health, money,
//! school, travel) each get `--docs` short documents of random topic words
//! joined the way the language is written, with function words between them
//! and no spaces. Related documents share words, so each document should be
//! linked by `similar_to` to documents of its own topic and to none of
//! another. The check prints, per language, how many documents have a
//! same-topic link (recall) and how many links cross topics (errors). With
//! `--baseline` it prints the same for another binary, to show the
//! difference.
//!
//! No independent library is involved: the generator knows the topic of each
//! document, so the expected links are written by hand from the plan. The
//! draws follow Python's `random.Random(7)`.

use std::collections::BTreeMap;
use std::path::Path;

use crate::common::{graph_json, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

type Topics = [(&'static str, &'static str); 4];

const TOPICS: [(&str, Topics); 4] = [
    (
        "zh",
        [
            (
                "health",
                "医院 医生 患者 治疗 药物 手术 护士 诊断 症状 疫苗 门诊 康复",
            ),
            (
                "money",
                "银行 贷款 利率 存款 投资 股票 基金 保险 汇率 债券 理财 账户",
            ),
            (
                "school",
                "学校 老师 学生 课程 考试 教材 大学 毕业 作业 教室 学期 成绩",
            ),
            (
                "travel",
                "汽车 地铁 公路 火车 机场 航班 驾驶 高速 公交 车站 旅客 路线",
            ),
        ],
    ),
    (
        "ja",
        [
            (
                "health",
                "病院 医者 患者 治療 薬 手術 看護師 診断 症状 ワクチン 外来 回復",
            ),
            (
                "money",
                "銀行 融資 金利 預金 投資 株式 保険 為替 債券 ファンド 口座 資産",
            ),
            (
                "school",
                "学校 先生 学生 授業 試験 教科書 大学 卒業 宿題 教室 学期 成績",
            ),
            (
                "travel",
                "自動車 地下鉄 道路 電車 空港 航空便 運転 高速道路 バス 駅 旅行者 経路",
            ),
        ],
    ),
    (
        "ko",
        [
            (
                "health",
                "병원 의사 환자 치료 약물 수술 간호사 진단 증상 백신 외래 회복",
            ),
            (
                "money",
                "은행 대출 금리 예금 투자 주식 보험 환율 채권 펀드 계좌 자산",
            ),
            (
                "school",
                "학교 선생님 학생 수업 시험 교과서 대학 졸업 숙제 교실 학기 성적",
            ),
            (
                "travel",
                "자동차 지하철 도로 기차 공항 항공편 운전 고속도로 버스 정류장 여행객 경로",
            ),
        ],
    ),
    (
        "th",
        [
            (
                "health",
                "โรงพยาบาล แพทย์ ผู้ป่วย การรักษา ยา ผ่าตัด พยาบาล วินิจฉัย อาการ วัคซีน",
            ),
            (
                "money",
                "ธนาคาร สินเชื่อ ดอกเบี้ย เงินฝาก การลงทุน หุ้น ประกัน อัตราแลกเปลี่ยน พันธบัตร บัญชี",
            ),
            (
                "school",
                "โรงเรียน ครู นักเรียน หลักสูตร การสอบ ตำราเรียน มหาวิทยาลัย การบ้าน ห้องเรียน เกรด",
            ),
            (
                "travel",
                "รถยนต์ รถไฟฟ้า ถนน รถไฟ สนามบิน เที่ยวบิน ขับรถ ทางด่วน รถเมล์ สถานี",
            ),
        ],
    ),
];

fn function_words(lang: &str) -> Vec<&'static str> {
    match lang {
        "zh" => vec!["的", "是", "在", "和", "了", "也", "有", "我们"],
        "ja" => vec!["の", "は", "を", "に", "が", "と", "です", "ます"],
        "ko" => vec!["은", "는", "이", "가", "을", "를", "에서", "입니다"],
        _ => vec!["และ", "ของ", "ใน", "ที่", "เป็น", "ได้", "มี", "การ"],
    }
}

fn stop(lang: &str) -> &'static str {
    match lang {
        "zh" | "ja" => "。",
        "ko" => ". ",
        _ => " ",
    }
}

fn doc(rng: &mut PyRandom, lang: &str, words: &[&str]) -> String {
    let function = function_words(lang);
    let mut out = String::new();
    for i in 0..rng.randint(30, 50) {
        out.push_str(rng.choice(words));
        if rng.random() < 0.5 {
            out.push_str(rng.choice(&function));
        }
        if i % 9 == 8 {
            out.push_str(stop(lang));
        } else if lang == "ko" {
            out.push(' ');
        }
    }
    out.push('\n');
    out
}

/// `(documents linked to their own topic, links across topics, similar_to links)`.
fn score(
    bin: &str,
    root: &Path,
    truth: &BTreeMap<String, &str>,
) -> Result<(usize, usize, usize), String> {
    let doc = graph_json(bin, root, &[])?;
    let mut linked = std::collections::BTreeSet::new();
    let (mut crossing, mut total) = (0, 0);
    for l in items(&doc, "links") {
        if text(l, "relation") != "similar_to" {
            continue;
        }
        total += 1;
        let (a, b) = (text(l, "source"), text(l, "target"));
        if truth.get(a) == truth.get(b) {
            linked.insert(a.to_string());
            linked.insert(b.to_string());
        } else {
            crossing += 1;
        }
    }
    Ok((linked.len(), crossing, total))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["baseline", "docs"])?;
    let docs = opts.num("docs", 10)?;
    let scratch = Scratch::new("cjk")?;
    let mut rng = PyRandom::new(7);
    let mut bad = 0;
    for (lang, topics) in TOPICS {
        let root = scratch.0.join(lang);
        let mut truth: BTreeMap<String, &str> = BTreeMap::new();
        for (topic, words) in topics {
            let words: Vec<&str> = words.split_whitespace().collect();
            for k in 0..docs {
                let name = format!("{topic}_{k}.txt");
                let chosen = rng.sample(&words, 8);
                write(&root.join(&name), doc(&mut rng, lang, &chosen))?;
                truth.insert(name, topic);
            }
        }
        if opts.broken {
            // Name the wrong topic for two documents: links to them cross.
            truth.insert("health_0.txt".to_string(), "money");
            truth.insert("travel_0.txt".to_string(), "school");
        }
        let n = truth.len();
        let (linked, crossing, links) = score(&opts.bin, &root, &truth)?;
        let mut line = format!(
            "{lang}: {linked}/{n} documents linked to their own topic, {crossing} links across topics, {links} similar_to links"
        );
        if let Some(base) = opts.get("baseline") {
            let (l0, c0, k0) = score(base, &root, &truth)?;
            line.push_str(&format!("  (baseline: {l0}/{n}, {c0} across, {k0} links)"));
        }
        println!("{line}");
        if (linked as f64) < n as f64 * 0.9 || crossing > 0 {
            bad += 1;
        }
    }
    println!(
        "{}",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} language(s) below the bar")
        }
    );
    verdict(bad, "language(s) below the bar")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Chinese or Japanese document has no space in it, a Korean one has
    /// a space after each word, and each document is 30 to 50 words.
    #[test]
    fn documents_are_written_the_way_each_language_is_written() {
        for (lang, topics) in TOPICS {
            let words: Vec<&str> = topics[0].1.split_whitespace().collect();
            let mut rng = PyRandom::new(7);
            let d = doc(&mut rng, lang, &words[..8]);
            assert!(d.ends_with('\n') && d.chars().count() > 30, "{lang}");
            match lang {
                "zh" | "ja" => assert!(!d.trim_end().contains(' '), "{lang}"),
                "ko" => assert!(d.contains(' ')),
                _ => {}
            }
        }
    }

    #[test]
    fn every_language_has_four_topics_of_ten_or_more_words() {
        assert_eq!(TOPICS.len(), 4);
        for (lang, topics) in TOPICS {
            for (topic, words) in topics {
                assert!(words.split_whitespace().count() >= 10, "{lang} {topic}");
            }
        }
    }
}
