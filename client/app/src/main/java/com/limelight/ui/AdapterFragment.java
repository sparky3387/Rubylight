package com.limelight.ui;


import android.app.Activity;
import android.app.Fragment;
import android.os.Bundle;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;

import com.limelight.R;
import com.limelight.preferences.PreferenceConfiguration;

/**
 * Reusable {@link Fragment} inflating an {@link AdaptiveGridView}, configuring its column
 * policy, and handing it to {@link AdapterFragmentCallbacks}.
 */
public class AdapterFragment extends Fragment {
    private AdapterFragmentCallbacks callbacks;

    @Override
    public void onAttach(Activity activity) {
        super.onAttach(activity);

        callbacks = (AdapterFragmentCallbacks) activity;
    }

    @Override
    public View onCreateView(LayoutInflater inflater, ViewGroup container,
                             Bundle savedInstanceState) {
        return inflater.inflate(callbacks.getAdapterFragmentLayoutId(), container, false);
    }

    @Override
    public void onActivityCreated(Bundle savedInstanceState) {
        super.onActivityCreated(savedInstanceState);
        AdaptiveGridView grid = getView().findViewById(R.id.fragmentView);
        int layout = callbacks.getAdapterFragmentLayoutId();
        grid.setColumnPolicy(layout == R.layout.pc_grid_view || layout == R.layout.pc_grid_cards,
                PreferenceConfiguration.readPreferences(getActivity()).smallIconMode);
        callbacks.receiveAbsListView(grid);
        UiNavigation.bindGrid(grid);
    }
}
