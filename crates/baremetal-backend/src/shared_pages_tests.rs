use super::shared_pages::{clip_runs, whole_pages, PAGE};

#[test]
fn shared_ranges_are_whole_pages_inside_the_length() {
    assert_eq!(whole_pages(&[(100, 3 * PAGE + 5)], 10 * PAGE), vec![(PAGE, 3 * PAGE)]);
    assert_eq!(whole_pages(&[(0, 10 * PAGE)], 5 * PAGE + 3), vec![(0, 5 * PAGE)], "cut to the length");
    assert_eq!(whole_pages(&[(2 * PAGE, 4 * PAGE), (0, 2 * PAGE)], 8 * PAGE), vec![(0, 4 * PAGE)], "sorted and merged");
    assert_eq!(whole_pages(&[(0, 3 * PAGE), (PAGE, 2 * PAGE)], 8 * PAGE), vec![(0, 3 * PAGE)], "one inside another");
    assert!(whole_pages(&[(5, PAGE - 1)], 8 * PAGE).is_empty(), "no whole page");
    assert!(whole_pages(&[(4 * PAGE, 6 * PAGE)], 3 * PAGE).is_empty(), "past the end");
}

#[test]
fn a_copy_brought_up_to_date_takes_only_the_bytes_it_does_not_share() {
    assert_eq!(clip_runs(vec![(0, 100)], &[]), (vec![(0, 100)], 0));
    assert_eq!(clip_runs(vec![(20, 10)], &[(0, 50)]), (vec![], 10), "all shared");
    assert_eq!(clip_runs(vec![(0, 100)], &[(20, 50)]), (vec![(0, 20), (50, 50)], 30), "a shared hole");
    assert_eq!(clip_runs(vec![(0, 100)], &[(10, 20), (30, 40)]), (vec![(0, 10), (20, 10), (40, 60)], 20));
    assert_eq!(clip_runs(vec![(60, 10)], &[(10, 20)]), (vec![(60, 10)], 0), "after the shared range");
    assert_eq!(clip_runs(vec![(5, 10)], &[(10, 20)]), (vec![(5, 5)], 5), "into the shared range");
    assert_eq!(clip_runs(vec![(15, 10)], &[(10, 20)]), (vec![(20, 5)], 5), "out of the shared range");
    assert_eq!(clip_runs(vec![(0, 10), (30, 10)], &[(5, 35)]), (vec![(0, 5), (35, 5)], 10), "two runs");
}
